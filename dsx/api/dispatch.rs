//! The service end of the local API, whatever the guest: the dispatch of every request any
//! guest's clients make, the users' guests it serves, and the part of a guest's own kind
//! ([`GuestApi`]) that answers the rest.
//!
//! The service takes each caller's user from the transport (the operating system reports
//! it) and acts on that user's guest only. Nothing a client sends can name another user.
//! A connection that breaks the rules is closed; the service and its other connections go
//! on.

use std::any::Any;
use std::collections::HashMap;
use std::sync::mpsc::TryRecvError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dsx_base::resize_trace::{self, detail_requested, ResizeTrace};
use dsx_files::held_folders::{states_from_wire, states_to_wire, FolderStates, HeldFolders};
use dsx_hal::app_audio::{self, AppAudioWatch};
use dsx_hal::geocode::{self, GeocodeOutcome, GeocodeQuery};
use dsx_hal::graphics_state::GraphicsState;
use dsx_hal::location::{Fix, LocationEvent, Wanted};
use dsx_hal::print::{
    self, Duplex, PrintDocument, PrintEvent, PrintLayout, PrintOutcome, PrintPdf,
};
use dsx_process::session::SessionState;
use dsx_protocol::control;
use dsx_protocol::host_api::types::{
    self, envelope::Body, request, response, Envelope, ErrorCode, Request, Response, Role,
};
use dsx_protocol::host_api::{decode, local_hello, send};
use dsx_protocol::queue::{Bell, Receiver};
use dsx_transport::local::{LocalListener, Peer, PeerIgnoringListener};
use dsx_transport::{Connection, Stop, TransportError};
use dsx_window::accessibility::{
    service_focus_trace_line, AccessibilityTarget, AccessibilityWatch, ActionRequest, ActionResult,
    FocusTrace, GuestAccessibility,
};
use dsx_window::app_windows::{self, AppWindowSettings};
use dsx_window::drag::{self, DragChunk, DragItem, DragOffer, DragOut, DragRead};
use dsx_window::ime::ImeEvent;
use dsx_window::input::{CaptureInput, InputEvent, PointerEvent, StreamPointers};
use dsx_window::keys::KeyEvent;
use dsx_window::notice_board::Board;
use dsx_window::screenshot::CaptureAsk;
use dsx_window::tasks::{AppSettingsPage, TaskRequest, TaskRequestError};
use dsx_window::touch_gestures::TouchGesturesState;
use dsx_window::widget_stacks;
use dsx_window::widgets::{
    self, AppIcon, MemoryWidgetPlacements, Placement, PreviewSource, Widget, WidgetError,
    WidgetEvent, WidgetFrame, WidgetGallery, WidgetPlacements, WidgetPreview, WidgetProvider,
    WidgetSize, WidgetWatch,
};

use crate::client::{ranges_from_wire, ranges_to_wire, Subsystem};
use crate::service::{
    app_full_screen_from_wire, carry_stream, error, nothing_expected, pass_on, settings_to_wire,
    unknown_request, GuestSettingsWire, NetworkStatus, NoGuestSettings, Outbox, ServiceFacts,
    UpdateProgram,
};
use crate::serving::{answer_requests, serve_clients};
use crate::settings::{MachineSettings, Settings, SettingsStore};
use crate::tasks::{
    event_to_wire, installed_of, installed_to_wire, tasks_to_wire, GuestTaskEvent, LastApps,
};

/// One user's guest, as the service drives it: what the service asks of every guest, whatever
/// its kind.
pub trait UserGuest: Send + Sync {
    /// The subsystem the guest belongs to, whose apps its tasks show.
    type Subsystem: Subsystem;

    fn state(&self) -> SessionState;
    /// Why it last stopped, in words a person can act on.
    fn last_reason(&self) -> Option<String>;
    /// What keeps it from being ready, and what to do, while something does.
    fn problem(&self) -> Option<String> {
        None
    }
    fn start(&self);
    /// As [`UserGuest::start`], and `reason` says who asked, for the log.
    fn start_because(&self, reason: &str) {
        let _ = reason;
        self.start();
    }
    fn stop(&self);
    /// The guest's own part of this user's guest: what only the local API's endpoints for that
    /// kind of guest use, such as installing its kind of app. The local API never looks inside
    /// it; the endpoints that use it know its type. `None` when this guest has no such part, and
    /// those endpoints answer as for a guest that cannot do what is asked. A guest that wraps
    /// another hands on the part of the one it wraps.
    fn guest_part(&self) -> Option<&dyn std::any::Any> {
        None
    }
    /// News about the guest image for the user, if there is any.
    fn update_notice(&self) -> Option<String> {
        None
    }
    /// Where an update of the subsystem itself stands, when this service updates it.
    fn program_update(&self) -> Option<crate::status::ProgramProgress<Self::Subsystem>> {
        None
    }
    /// Lets this guest restart by itself into a guest image downloaded while it runs
    /// (`on`), or leaves the image for its next start, as the user's image auto-restart
    /// setting says.
    fn image_auto_restart(&self, on: bool) {
        let _ = on;
    }
    /// The runtime ID of the VM (such as a GUID on Windows), if it runs in one that has an ID.
    /// `None` does not say that the guest is not running: [`UserGuest::state`] says that.
    fn vm_id(&self) -> Option<String> {
        None
    }
    /// Rings `bell` whenever what [`UserGuest::state`], [`UserGuest::last_reason`] or
    /// [`UserGuest::vm_id`] says may have changed. The watch of the status waits on it
    /// instead of asking every so often. Nothing rings it for a guest whose state never
    /// changes.
    fn ring_on_status_change(&self, bell: &Bell) {
        let _ = bell;
    }
    /// The app tasks of this guest now, and every change to them from now on. `None` when
    /// this guest does not report its tasks.
    fn watch_tasks(&self) -> Option<dsx_window::tasks::TaskWatch<AppOf<Self>>> {
        None
    }
    /// Shows `kept`, the installed apps the host kept from before, among the tasks until this
    /// the guest lists its own, and has `keeper` keep every list it gives from now on, so the
    /// apps can be shown and set up while the guest is stopped, even after the host restarted.
    /// A guest that does not report its tasks keeps nothing.
    fn keep_installed(
        &self,
        kept: dsx_window::tasks::KeptApps<AppOf<Self>>,
        keeper: dsx_window::tasks::InstalledKeeper<AppOf<Self>>,
    ) {
        let _ = (kept, keeper);
    }
    /// A window manager of this guest's user began (`true`) or stopped (`false`) watching
    /// the tasks. A guest that keeps the window manager running looks at it again then.
    fn window_manager_watching(&self, watching: bool) {
        let _ = watching;
    }
    /// Asks this guest to close a task or to launch an app.
    fn request(&self, request: TaskRequest) -> Result<(), TaskRequestError> {
        let _ = request;
        Err(TaskRequestError::Failed(format!(
            "this {} does not take requests about its tasks",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Passes pointer input in a task's window to this guest. Required, with key and text
    /// input, so a wrapper around another the guest cannot silently drop input by not
    /// forwarding it.
    fn pointer(&self, event: &PointerEvent) -> Result<(), TaskRequestError>;
    /// Passes a key pressed or released in a task's window to this guest.
    fn key(&self, event: &KeyEvent) -> Result<(), TaskRequestError>;
    /// Asks the window manager for the frame task `task_id`'s window shows, for a picture
    /// of the app, or for what else `ask` says; it answers with AnswerCaptureFrame naming
    /// `capture_id`. False when the guest has no such task.
    fn capture_frame(
        &self,
        task_id: i32,
        capture_id: u64,
        ask: CaptureAsk,
    ) -> Result<bool, TaskRequestError>;
    /// A program is about to use task `task_id`, whose window need not be shown. A guest that
    /// rests because no window is shown wakes as for a window shown, and this returns once the
    /// task can be read and takes input, or after a bound when it cannot. A guest that does not
    /// rest, or does not run, returns at once.
    fn ready_task(&self, task_id: i32);
    /// Passes text composed or committed in a task's window to this guest.
    fn ime(&self, event: &ImeEvent) -> Result<(), TaskRequestError>;
    /// Passes the mouse of a task that holds pointer capture, or the end of the capture, to
    /// this guest.
    fn captured(&self, event: &CaptureInput) -> Result<(), TaskRequestError>;
    /// Lets this guest be frozen once it has been in Doze a while (`on`), or never, as the
    /// user's freeze setting says.
    fn freeze_when_idle(&self, on: bool) {
        let _ = on;
    }
    /// Freezes this guest until a task window is shown again.
    fn freeze(&self) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed(format!(
            "this {} cannot be frozen",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Shares the user's clipboard with this guest (`on`) or stops, as the user's clipboard
    /// setting says.
    fn share_clipboard(&self, on: bool);
    /// The host has just started listening on this guest's device port `port`, so a HAL in
    /// it that could not reach the port tries again.
    fn device_port_listening(&self, port: u32) {
        let _ = port;
    }
    /// The window this guest's running boot has its graphics memory in, whose cap its renderer
    /// keeps to: `None` by default, and while the guest does not run.
    fn graphics_window(&self) -> Option<dsx_hal::graphics_memory::DataWindow> {
        None
    }
    /// The http and https links this guest opens from now on, while they go to the host.
    /// `None` when this guest does not send its links.
    fn watch_links(&self) -> Option<Receiver<String>> {
        None
    }
    /// How this guest reaches the network, for one that is on the host's own and follows it.
    /// `None` for one that cannot say.
    fn network(&self) -> Option<NetworkStatus> {
        None
    }
    /// Shows the user's host folders named in `folders` in this guest's shared storage
    /// while `on`, as the user's file sharing setting says.
    fn share_folders(&self, on: bool, folders: Vec<String>) {
        let _ = (on, folders);
    }
    /// The user's shared folders, where a program of theirs holds them for this guest. `None`
    /// where the host's service opens them itself.
    fn held_folders(&self) -> Option<Arc<HeldFolders>> {
        None
    }
    /// The program that holds the folders said what became of them, or is gone: the guest is
    /// shown what it has now, and whoever follows the settings hears of it.
    fn held_folders_changed(&self) {}
    /// Lets this guest trust the root certificates a user or an administrator added to the
    /// computer (`on`), or takes them away, as the user's setting says.
    fn trust_host_certificates(&self, on: bool) {
        let _ = on;
    }
    /// The root certificates added to the computer that this guest is given while the user's
    /// setting is on. Empty when this guest reads no trust store.
    fn host_certificates(&self) -> Vec<dsx_hal::host_certificates::ImportedCertificate> {
        Vec::new()
    }
    /// What the user is told about this guest by a program in their session, which this service is
    /// not in. `None` when it tells them nothing that way.
    fn notices(&self) -> Option<Arc<Board>> {
        None
    }
    /// The print jobs this guest's apps start from now on, and their documents. `None` when
    /// it does not print on the host.
    fn watch_print_jobs(&self) -> Option<Receiver<PrintEvent>> {
        None
    }
    /// Asks the app that prints one of this guest's print jobs for its document laid out as
    /// `layout`.
    fn lay_out_print_job(
        &self,
        job_id: u32,
        layout_id: u32,
        layout: &PrintLayout,
    ) -> Result<(), TaskRequestError> {
        let _ = (job_id, layout_id, layout);
        Err(TaskRequestError::Failed(format!(
            "this {} does not print on the host",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Tells this guest what became of one of its print jobs.
    fn print_result(&self, job_id: u32, outcome: &PrintOutcome) -> Result<(), TaskRequestError> {
        let _ = (job_id, outcome);
        Err(TaskRequestError::Failed(format!(
            "this {} does not print on the host",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// The address lookups of this guest's apps from now on. `None` when the host does not
    /// answer them.
    fn watch_geocoding(&self) -> Option<Receiver<GeocodeQuery>> {
        None
    }
    /// Tells this guest what one of its lookups found.
    fn geocode_result(
        &self,
        query_id: u32,
        outcome: &GeocodeOutcome,
    ) -> Result<(), TaskRequestError> {
        let _ = (query_id, outcome);
        Err(TaskRequestError::Failed(format!(
            "this {} does not look addresses up on the host",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Whether this guest wants the host's location, from what it wants now on. `None`
    /// when it takes no location from the host.
    fn watch_location(&self) -> Option<Receiver<Wanted>> {
        None
    }
    /// What the host's location service reported, for this guest while it wants a location.
    fn host_location(&self, event: LocationEvent) {
        let _ = event;
    }
    /// Serves this guest's Bluetooth from now on. `None` when it takes none from the host.
    fn serve_bluetooth(&self) -> Option<dsx_hal::bluetooth::relay::Served> {
        None
    }
    /// A message of client `server`'s for this guest's Bluetooth.
    fn bluetooth_answer(&self, server: u64, envelope: control::Envelope) -> Result<(), String> {
        let _ = (server, envelope);
        Err(format!(
            "this {} takes no Bluetooth from the host",
            Self::Subsystem::IDENTITY.guest
        ))
    }
    /// Client `server` no longer serves this guest's Bluetooth.
    fn bluetooth_server_gone(&self, server: u64) {
        let _ = server;
    }
    /// Which app each output of this guest's sound plays and its volume, now and every list
    /// after it. `None` when it says nothing of its outputs.
    fn watch_app_audio(&self) -> Option<AppAudioWatch> {
        None
    }
    /// The widgets this guest hosts now and every change to them. `None` when it hosts none.
    fn watch_widgets(&self) -> Option<WidgetWatch> {
        None
    }
    /// The widgets this guest hosts now, in ID order.
    fn widgets(&self) -> Vec<(i32, WidgetProvider)> {
        Vec::new()
    }
    /// Tells every watch of the widgets that the widgets `ids` are placed anew, as when the guest
    /// describes them again, so each reads their placements again: a change to a widget stack
    /// moves widgets no window reported.
    fn announce_widgets(&self, ids: &[i32]) {
        let _ = ids;
    }
    /// The widgets the apps in this guest offer.
    fn widget_providers(&self) -> Result<Vec<WidgetProvider>, WidgetError> {
        Err(WidgetError::Refused(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// The widgets the apps in this guest offer, and with `lazy_previews` without their
    /// previews and with each app's icon once instead. One that keeps no icons apart from
    /// its widgets gives its widgets as [`widget_providers`](Self::widget_providers) does.
    fn widget_gallery(&self, lazy_previews: bool) -> Result<WidgetGallery, WidgetError> {
        let _ = lazy_previews;
        self.widget_providers().map(|providers| WidgetGallery {
            providers,
            app_icons: Vec::new(),
        })
    }
    /// The previews of the widgets `providers` names, in that order, each once.
    fn widget_previews(&self, providers: &[String]) -> Result<Vec<WidgetPreview>, WidgetError> {
        let _ = providers;
        Err(WidgetError::Refused(format!(
            "this {} does not draw widget previews",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Places a new widget of `provider` and returns its ID.
    fn add_widget(&self, provider: &str) -> Result<i32, WidgetError> {
        let _ = provider;
        Err(WidgetError::Refused(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Removes a widget.
    fn remove_widget(&self, widget_id: i32) -> Result<(), TaskRequestError> {
        let _ = widget_id;
        Err(TaskRequestError::Failed(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Opens a placed widget's setup again and waits for the user to finish it (Ok) or leave
    /// it (Refused, with the reason).
    fn reconfigure_widget(&self, widget_id: i32) -> Result<(), WidgetError> {
        let _ = widget_id;
        Err(WidgetError::Refused(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Tells this guest the size of a widget's window.
    fn resize_widget(&self, widget_id: i32, size: WidgetSize) -> Result<(), TaskRequestError> {
        let _ = (widget_id, size);
        Err(TaskRequestError::Failed(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Passes pointer input in a widget's window to this guest.
    fn widget_pointer(&self, pointer: control::WidgetPointer) -> Result<(), TaskRequestError> {
        let _ = pointer;
        Err(TaskRequestError::Failed(format!(
            "this {} does not host widgets",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Asks this guest to read its installed apps again, sizes included, and waits for the
    /// fresh list, which the watch of its tasks then carries.
    fn refresh_apps(&self) -> Result<(), TaskRequestError> {
        Err(TaskRequestError::Failed(format!(
            "this {} cannot list its apps again",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// The pointer left a task's window with a button held (`out`): what an app is dragging
    /// out of it, which the guest hands over, or `None` when nothing is being dragged.
    fn drag_out(&self, out: DragOut) -> Result<Option<DragOffer>, TaskRequestError> {
        let _ = out;
        Ok(None)
    }
    /// Part of a file of a drag this guest handed over.
    fn read_drag(&self, read: DragRead) -> Result<DragChunk, TaskRequestError> {
        let _ = read;
        Err(TaskRequestError::Failed(format!(
            "this {} cannot send dragged files",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Ends a drag this guest handed over, dropped or cancelled.
    fn end_drag(&self, drag_id: u32, dropped: bool) -> Result<(), TaskRequestError> {
        let _ = (drag_id, dropped);
        Ok(())
    }
    /// Opens one of the guest's settings pages of `package` (`page`), or the list of every app
    /// when it is `None`. A guest that only has the app's info page opens that one.
    fn open_app_settings_page(
        &self,
        package: Option<&str>,
        page: AppSettingsPage,
    ) -> Result<(), TaskRequestError> {
        match page {
            AppSettingsPage::Details => self.open_app_settings(package),
            AppSettingsPage::AspectRatio
            | AppSettingsPage::OpenByDefault
            | AppSettingsPage::Notifications => Err(TaskRequestError::Failed(format!(
                "this {} cannot open that settings page of an app",
                Self::Subsystem::IDENTITY.guest
            ))),
        }
    }
    /// Watches a task's accessibility tree; the guest reads it while any watch of the task
    /// lasts. `None` when this guest does not export its accessibility tree.
    fn watch_accessibility(&self, task_id: i32) -> Option<AccessibilityWatch> {
        let _ = task_id;
        None
    }
    /// Asks this guest to do an action on a node of a task; the answer arrives on the
    /// task's watches.
    fn accessibility_action(
        &self,
        task_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        let _ = (task_id, action);
        Err(TaskRequestError::Failed(format!(
            "this {} does not export its accessibility tree",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Watches the accessibility tree of the desktop widget `widget_id`; the guest reads the
    /// widget's nodes while any watch of it lasts. `None` when this guest does not export
    /// its widgets' trees.
    fn watch_widget_accessibility(&self, widget_id: i32) -> Option<AccessibilityWatch> {
        let _ = widget_id;
        None
    }
    /// Asks this guest to do an action on a node of a desktop widget; the answer arrives on
    /// the widget's watches.
    fn widget_accessibility_action(
        &self,
        widget_id: i32,
        action: &ActionRequest,
    ) -> Result<(), TaskRequestError> {
        let _ = (widget_id, action);
        Err(TaskRequestError::Failed(format!(
            "this {} does not export its widgets' accessibility trees",
            Self::Subsystem::IDENTITY.guest
        )))
    }
    /// Opens the guest's own settings of `package` in a window of its own, or the list of every
    /// app when it is `None`.
    fn open_app_settings(&self, package: Option<&str>) -> Result<(), TaskRequestError> {
        let _ = package;
        Err(TaskRequestError::Failed(format!(
            "this {} cannot open its app settings",
            Self::Subsystem::IDENTITY.guest
        )))
    }
}

/// The apps of the guest `U`, as its subsystem knows them.
pub type AppOf<U> = <<U as UserGuest>::Subsystem as Subsystem>::App;

/// The environment variable that turns on the per-stage lines of the resize trace in the
/// subsystem `S`'s processes: its short name followed by `_RESIZE_TRACE`. Any value but empty
/// or `0` turns them on.
pub fn resize_trace_env<S: Subsystem>() -> String {
    format!("{}_RESIZE_TRACE", S::IDENTITY.short)
}

/// Finds or creates the guest of a user, as `U`.
pub trait UserGuests<U: ?Sized>: Send + Sync {
    /// The guest of `user` (an identity as the transport reports it), created on first use.
    /// An error says why this user cannot have one.
    fn guest(&self, user: &str) -> Result<Arc<U>, String>;
    /// The users whose the guest is not stopped, with its state.
    fn running(&self) -> Vec<(String, SessionState)>;
    /// Stops every user's guest and waits at most `timeout` for all of them. Returns the
    /// users whose the guest had not stopped by then, with its state.
    fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)>;
    /// Every user's guest made so far, running or not, for a change to a setting of the
    /// computer's that each of them follows.
    fn existing(&self) -> Vec<(String, Arc<U>)> {
        Vec::new()
    }
    /// Rings `bell` whenever any user's guest changes its state or VM
    /// ([`UserGuest::ring_on_status_change`]), and when a user's guest is made, so the
    /// service's own work that follows every guest sleeps until then.
    fn ring_on_change(&self, bell: &Bell);
}

/// One guest per user, each created by `create` the first time its user asks.
///
/// Making one may take long. Everybody else is answered meanwhile: only who asks for a guest
/// that is not made yet waits for it.
pub struct PerUser<F, U: ?Sized> {
    create: F,
    androids: Mutex<HashMap<String, Arc<U>>>,
    /// Held while a guest is made, so each user has one. `androids` is not held with it.
    making: Mutex<()>,
    /// The bells of [`UserGuests::ring_on_change`], given to each guest as it is made.
    followers: Mutex<Vec<Bell>>,
}

impl<F, U: ?Sized> PerUser<F, U>
where
    F: Fn(&str) -> Result<Arc<U>, String> + Send + Sync,
{
    pub fn new(create: F) -> PerUser<F, U> {
        PerUser {
            create,
            androids: Mutex::new(HashMap::new()),
            making: Mutex::new(()),
            followers: Mutex::new(Vec::new()),
        }
    }
}

/// The users of `androids` whose the guest is not stopped, with its state.
pub fn running_of<'a, U: ?Sized + UserGuest + 'a>(
    androids: impl IntoIterator<Item = (&'a String, &'a Arc<U>)>,
) -> Vec<(String, SessionState)> {
    androids
        .into_iter()
        .map(|(user, android)| (user.clone(), android.state()))
        .filter(|(_, state)| *state != SessionState::Stopped)
        .collect()
}

/// Stops every guest of `androids` and waits at most `timeout` for all of them. Returns
/// the users whose the guest had not stopped by then, with its state.
pub fn stop_every<U: ?Sized + UserGuest>(
    androids: Vec<(String, Arc<U>)>,
    timeout: Duration,
) -> Vec<(String, SessionState)> {
    // A computer that sleeps meanwhile takes none of the time.
    let deadline = dsx_process::awake::now() + timeout;
    let watched: Vec<&U> = androids.iter().map(|(_, a)| a.as_ref()).collect();
    let mut running = Vec::new();
    let mut asked = false;
    loop {
        let left = deadline.saturating_sub(dsx_process::awake::now());
        let stopped = wait_for_status(
            &watched,
            Instant::now() + left,
            || {
                if !std::mem::replace(&mut asked, true) {
                    for (_, android) in &androids {
                        android.stop();
                    }
                }
            },
            || {
                running = running_of(androids.iter().map(|(user, android)| (user, android)));
                running.is_empty()
            },
        );
        if stopped || dsx_process::awake::now() >= deadline {
            return running;
        }
    }
}

/// Does `act`, then sleeps until `done` holds or `deadline` passes, and says whether `done`
/// held. `done` is asked first and again each time one of `androids` says its status may have
/// changed ([`UserGuest::ring_on_status_change`]), so nothing looks on a timer. The bell is
/// given to each guest before `act`, so a change `act` causes is never missed.
pub fn wait_for_status<U: ?Sized + UserGuest>(
    androids: &[&U],
    deadline: Instant,
    act: impl FnOnce(),
    mut done: impl FnMut() -> bool,
) -> bool {
    let changed = Bell::new();
    for android in androids {
        android.ring_on_status_change(&changed);
    }
    act();
    let mut seen = 0;
    let held = loop {
        if done() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        if !changed.wait_until(&mut seen, Some(deadline)) {
            break done();
        }
    };
    // A closed bell is let go by whatever rings it at its next change.
    changed.closer().close();
    held
}

impl<F, U: ?Sized> PerUser<F, U> {
    fn made(&self, user: &str) -> Option<Arc<U>> {
        self.androids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user)
            .cloned()
    }

    fn snapshot(&self) -> Vec<(String, Arc<U>)> {
        self.androids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(user, android)| (user.clone(), Arc::clone(android)))
            .collect()
    }
}

impl<F, U: ?Sized + UserGuest> UserGuests<U> for PerUser<F, U>
where
    F: Fn(&str) -> Result<Arc<U>, String> + Send + Sync,
{
    fn guest(&self, user: &str) -> Result<Arc<U>, String> {
        if let Some(android) = self.made(user) {
            return Ok(android);
        }
        let making = self.making.lock().unwrap_or_else(|e| e.into_inner());
        // Another request may have made it while this one waited.
        if let Some(android) = self.made(user) {
            return Ok(android);
        }
        let android = (self.create)(user)?;
        self.androids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(user.to_string(), Arc::clone(&android));
        drop(making);
        for bell in self
            .followers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
        {
            android.ring_on_status_change(bell);
            bell.ring();
        }
        Ok(android)
    }
    fn running(&self) -> Vec<(String, SessionState)> {
        let androids = self.snapshot();
        running_of(androids.iter().map(|(user, android)| (user, android)))
    }
    fn stop_all(&self, timeout: Duration) -> Vec<(String, SessionState)> {
        stop_every(self.snapshot(), timeout)
    }
    fn existing(&self) -> Vec<(String, Arc<U>)> {
        self.snapshot()
    }
    fn ring_on_change(&self, bell: &Bell) {
        // Kept first, so a guest made meanwhile gets it either way.
        self.followers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(bell.clone());
        for (_, android) in self.snapshot() {
            android.ring_on_status_change(bell);
        }
    }
}

/// Carries the Bluetooth of `android` between it and the client on `connection`, until either
/// goes away.
fn carry_bluetooth<U: ?Sized + UserGuest>(
    connection: Box<dyn Connection>,
    peer: &Peer,
    android: &U,
    served: &dsx_hal::bluetooth::relay::Served,
) {
    let bell = Bell::new();
    served.requests.ring(&bell);
    carry_stream::<U::Subsystem>(
        connection,
        peer,
        "serves Bluetooth",
        bell,
        |out| {
            pass_on(&served.requests, |request| {
                out.send(Body::BluetoothServiceFrame(types::BluetoothServiceFrame {
                    control: dsx_protocol::encode(&request),
                }))
            })
        },
        |frame, _| {
            let carried = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::BluetoothServiceFrame(frame)),
                }) => dsx_protocol::decode(&frame.control).map_err(|e| e.to_string()),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than Bluetooth on a \
                         connection that serves it; closing its connection",
                        peer.user
                    );
                    return false;
                }
                Err(error) => Err(error.to_string()),
            };
            match carried {
                Ok(envelope) => {
                    if let Err(why) = android.bluetooth_answer(served.id, envelope) {
                        eprintln!(
                            "local API: a client of {} sent a Bluetooth message the host never \
                             sends ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                }
                Err(why) => eprintln!(
                    "local API: a client of {} sent an unreadable frame on a connection that \
                     serves Bluetooth ({why}); dropping it",
                    peer.user
                ),
            }
            true
        },
    );
}

/// What a watch's client receives for one message from the guest.
fn client_body(update: GuestAccessibility) -> Body {
    match update {
        GuestAccessibility::Tree(tree) => Body::AccessibilityTree(tree.to_host_api()),
        GuestAccessibility::ActionResult(result) => {
            Body::AccessibilityActionResult(result.to_host_api())
        }
        GuestAccessibility::Announcement(announcement) => {
            Body::AccessibilityAnnouncement(announcement.to_host_api())
        }
    }
}

/// Logs when a tree the service passes on moves the focus, with the time it passed.
/// The line starts with the caller's user, so the user's diagnostics archive keeps it.
fn trace_focus(
    trace: &mut FocusTrace,
    update: &GuestAccessibility,
    target: AccessibilityTarget,
    user: &str,
) {
    if let GuestAccessibility::Tree(tree) = update {
        if let Some(line) = trace.moved(tree, target, "the host service sent it on") {
            eprintln!("{}", service_focus_trace_line(user, &line));
        }
    }
}

/// Says which guest image the next start boots. An image update changes it while the
/// service runs, so the service asks each time a client reads the settings.
pub type GuestVersionSource = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// The part of the local API that belongs to one kind of guest: the requests only that guest
/// answers, what it adds to the settings, and what it looks after while the service runs. The
/// service answers every request any guest has, and hands the rest to its guest's part
/// ([`HostApiService::with_guest`]), so another guest plugs in its own without the service
/// changing. A service without one answers those requests as unknown.
pub trait GuestApi<U: ?Sized + UserGuest + 'static>: Send + Sync {
    /// The part itself, so the guest's own side finds it again ([`HostApiService::guest`]).
    fn as_any(&self) -> &dyn Any;

    /// The part itself, to set it up while the service is built
    /// ([`HostApiService::guest_mut`]).
    fn as_any_mut(&mut self) -> &mut dyn Any;

    /// Starts what the part looks after while `service` accepts connections, until `stop`.
    /// Called once, before the first connection is taken.
    fn serve(&self, service: &Arc<ApiService<U>>, stop: &Stop) {
        let _ = (service, stop);
    }

    /// Serves `request` from `peer`, one the service does not answer itself. Returns the
    /// connection with the answer to send on it, or `None` when the part kept the connection
    /// (a request that streams on a connection of its own) and the service is done with it.
    fn serve_request(
        &self,
        service: &ApiService<U>,
        connection: Box<dyn Connection>,
        peer: &Peer,
        request: Request,
    ) -> Option<(Box<dyn Connection>, Response)> {
        let _ = (service, peer);
        Some((connection, unknown_request(request.id)))
    }

    /// Whether `name` can name one of the guest's apps; a request about an app with any other
    /// name is refused before it reaches the guest.
    fn valid_app_name(&self, name: &str) -> bool {
        let _ = name;
        true
    }

    /// Adds what the part says about each of `user`'s apps to the list the service answers.
    fn fill_apps(&self, service: &ApiService<U>, user: &str, installed: &mut types::InstalledApps) {
        let _ = (service, user, installed);
    }

    /// How the guest's own settings travel in the settings message.
    fn settings_wire(&self) -> &dyn GuestSettingsWire {
        &NoGuestSettings
    }

    /// What the log line of a change of the settings says of the guest's own settings `settings`:
    /// each part with the setting every guest has that it follows, by its name in the
    /// settings file.
    fn settings_said(&self, settings: &Settings) -> Vec<(&'static str, String)> {
        let _ = settings;
        Vec::new()
    }

    /// Adds the part's own settings, and what it reports about them, to `wire`: the settings
    /// `settings` of `user` as the service answers them.
    fn settings_into(
        &self,
        service: &ApiService<U>,
        user: &str,
        settings: &Settings,
        store: &dyn SettingsStore,
        wire: &mut types::Settings,
    ) {
        let _ = (service, user, settings, store, wire);
    }

    /// What of the part's own settings a watch of the status compares to tell `user` their
    /// settings changed though nobody saved them; empty when there is nothing.
    fn watched_settings(&self, service: &ApiService<U>, user: &str) -> String {
        let _ = (service, user);
        String::new()
    }

    /// Makes `user`'s running guest `android` follow the part's own settings in `settings`,
    /// just saved, after the settings every guest has. An error is the answer to the change,
    /// though the settings stay saved.
    fn apply_settings(
        &self,
        service: &ApiService<U>,
        user: &str,
        android: &U,
        store: &dyn SettingsStore,
        settings: &Settings,
    ) -> Result<(), String> {
        let _ = (service, user, android, store, settings);
        Ok(())
    }

    /// Follows `user`'s change of the settings that apply to every user of the computer, from
    /// `before` to `settings`: what each user's guest does at once.
    fn machine_settings_changed(
        &self,
        service: &ApiService<U>,
        user: &str,
        store: &dyn SettingsStore,
        before: &MachineSettings,
        settings: &Settings,
    ) {
        let _ = (service, user, store, before, settings);
    }

    /// What the part does for each running guest when the organization's policy changes,
    /// before the watches of the status hear of it; `None` when it does nothing.
    fn policy_follower(&self) -> Option<PolicyFollower<U>> {
        None
    }

    /// Hears that a window manager of `user` started watching the tasks (`watching`), or that
    /// it stopped. It counts from before the window manager has its answer, so what it serves
    /// finds it as soon as it can.
    fn window_manager_watching(&self, user: &str, watching: bool) {
        let _ = (user, watching);
    }

    /// The guest's versions as `peer` would be told them now, for the watch of the status to
    /// tell when they change; `None` where the guest keeps no versions to choose from.
    fn versions_now(&self, service: &ApiService<U>, peer: &Peer) -> Option<types::AndroidVersions> {
        let _ = (service, peer);
        None
    }
}

/// What a guest's part does for one running guest, by user, when the organization's policy
/// changes ([`GuestApi::policy_follower`]).
pub type PolicyFollower<U> = Box<dyn Fn(&str, &U, &dyn SettingsStore) + Send + Sync>;

/// The part of a service with no guest of its own: it knows no request of its own and adds
/// nothing to the settings.
struct NoGuest;

impl<U: ?Sized + UserGuest + 'static> GuestApi<U> for NoGuest {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

/// The service end of the local API.
pub struct ApiService<U: ?Sized + UserGuest + 'static> {
    guests: Arc<dyn UserGuests<U>>,
    /// The guest's own part of the API.
    guest: Box<dyn GuestApi<U>>,
    program: Option<Arc<dyn UpdateProgram>>,
    settings: Option<(Arc<dyn SettingsStore>, ServiceFacts)>,
    /// The organization's policy the settings follow, for the settings it decides.
    org_policy: Option<Arc<crate::org_policy::OrganizationPolicy>>,
    guest_version: Option<GuestVersionSource>,
    /// Reports each user's network with the settings.
    hello: types::Hello,
    handshake_timeout: Duration,
    /// Logs when each resize was handed to the guest, and how long that took.
    resize_trace: Mutex<ResizeTrace>,
    /// Where each user's widget windows are.
    placements: Arc<dyn WidgetPlacements>,
    /// What each user's window manager last said about the host's touch gestures, by user.
    touch_gestures: Mutex<HashMap<String, TouchGesturesState>>,
    /// What each user's window manager last said its graphics renderer runs on, by user.
    graphics: Mutex<HashMap<String, GraphicsState>>,
    /// Each save of settings, which the watches of the status pass on.
    settings_saves: Arc<SettingsSaves>,
    /// The pictures of apps that wait for the window manager.
    captures: crate::screenshots::Captures,
}

/// The saves of settings through this service, for the watches of the status: how many there
/// have been, and the bells of the watches waiting for the next. Every save rings every watch,
/// since the machine's settings belong to every user; a watch only says that settings were
/// saved, and its client reads its own again.
#[derive(Default)]
struct SettingsSaves {
    count: std::sync::atomic::AtomicU64,
    bells: dsx_protocol::queue::Bells,
}

impl SettingsSaves {
    fn saved(&self) {
        self.count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.bells.ring();
    }

    fn count(&self) -> u64 {
        self.count.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl<U: ?Sized + UserGuest + 'static> ApiService<U> {
    pub fn new(guests: Arc<dyn UserGuests<U>>, build: &str) -> ApiService<U> {
        ApiService {
            guests,
            guest: Box::new(NoGuest),
            program: None,
            settings: None,
            org_policy: None,
            guest_version: None,
            hello: local_hello(Role::Service, build),
            handshake_timeout: Duration::from_secs(5),
            resize_trace: Mutex::new(ResizeTrace::new(
                detail_requested(
                    std::env::var(resize_trace_env::<U::Subsystem>())
                        .ok()
                        .as_deref(),
                    false,
                ),
                Instant::now(),
            )),
            placements: Arc::new(MemoryWidgetPlacements::default()),
            touch_gestures: Mutex::new(HashMap::new()),
            graphics: Mutex::new(HashMap::new()),
            settings_saves: Arc::new(SettingsSaves::default()),
            captures: crate::screenshots::Captures::default(),
        }
    }

    /// The pictures of apps that wait for the window manager.
    pub(crate) fn captures(&self) -> &crate::screenshots::Captures {
        &self.captures
    }

    /// Hands the requests only `guest`'s kind of guest answers, and its part of the settings,
    /// to `guest`, in place of the part the service had.
    pub fn with_guest(mut self, guest: impl GuestApi<U> + 'static) -> ApiService<U> {
        self.guest = Box::new(guest);
        self
    }

    /// The guest's part of the service, when it is a `T`.
    pub fn guest<T: 'static>(&self) -> Option<&T> {
        self.guest.as_any().downcast_ref()
    }

    /// The guest's part of the service, when it is a `T`, to set it up while the service is
    /// built.
    pub fn guest_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.guest.as_any_mut().downcast_mut()
    }

    /// Each user's guest.
    pub fn guests(&self) -> &Arc<dyn UserGuests<U>> {
        &self.guests
    }

    /// Where the settings are kept, and what the service reports with them; none for a
    /// service that keeps no settings.
    pub fn settings_store(&self) -> Option<&(Arc<dyn SettingsStore>, ServiceFacts)> {
        self.settings.as_ref()
    }

    /// Where each user's widget windows are kept.
    pub fn placements(&self) -> &Arc<dyn WidgetPlacements> {
        &self.placements
    }

    /// The build the service names itself by to its clients.
    pub fn build(&self) -> &str {
        &self.hello.build
    }

    /// Tells every watch of the status that settings were saved, as a save through the service
    /// does.
    pub fn settings_saved(&self) {
        self.settings_saves.saved();
    }

    /// Keeps where each user's widget windows are in `placements`, which outlives the
    /// service; without it they are kept in memory.
    pub fn with_widget_placements(
        mut self,
        placements: Arc<dyn WidgetPlacements>,
    ) -> ApiService<U> {
        self.placements = placements;
        self
    }

    /// Turns on the per-stage resize trace lines, as when the file that asks for them is
    /// present.
    pub fn with_resize_trace_detail(self, detailed: bool) -> ApiService<U> {
        if detailed {
            *self.resize_trace.lock().unwrap_or_else(|e| e.into_inner()) =
                ResizeTrace::new(true, Instant::now());
        }
        self
    }

    /// The service that answers a request to update the subsystem itself with `program`.
    pub fn with_program_updates(mut self, program: Arc<dyn UpdateProgram>) -> ApiService<U> {
        self.program = Some(program);
        self
    }

    /// The service that keeps the settings in `store` and reports `facts` with them.
    pub fn with_settings(
        mut self,
        store: Arc<dyn SettingsStore>,
        facts: ServiceFacts,
    ) -> ApiService<U> {
        // The resize trace setting turns on the service's per-stage lines too.
        let detailed = store.machine().resize_trace;
        self.settings = Some((store, facts));
        self.with_resize_trace_detail(detailed)
    }

    /// Reports the guest image version `source` gives with the settings, in place of the
    /// one in the facts.
    pub fn with_guest_version(mut self, source: GuestVersionSource) -> ApiService<U> {
        self.guest_version = Some(source);
        self
    }

    /// Follows the organization's `policy`: the settings report the settings it decides as
    /// managed, the service refuses to change them, and each change of the policy reaches every
    /// running guest at once, as its own part follows it ([`GuestApi::policy_follower`]), without
    /// a restart. Its part is the one the service has when this is called. The settings store given to [`Self::with_settings`] must be a
    /// [`crate::org_policy::ManagedSettings`] over the same policy, so what it decides wins
    /// everywhere the settings are read.
    pub fn with_organization_policy(
        mut self,
        policy: Arc<crate::org_policy::OrganizationPolicy>,
    ) -> ApiService<U> {
        if let Some((store, _)) = &self.settings {
            let store = Arc::clone(store);
            let androids = Arc::clone(&self.guests);
            let follow = self.guest.policy_follower();
            let saves = Arc::clone(&self.settings_saves);
            policy.on_change(Box::new(move |_, _| {
                if let Some(follow) = &follow {
                    for (user, android) in androids.existing() {
                        follow(&user, android.as_ref(), store.as_ref());
                    }
                }
                // What the settings report changed, so every watch of the status says so and
                // the settings apps show the new locks without asking on a timer.
                saves.saved();
            }));
        }
        self.org_policy = Some(policy);
        self
    }

    /// The organization's policy as it stands; none when the service follows none.
    pub fn org_policy_now(&self) -> crate::org_policy::OrgPolicy {
        self.org_policy
            .as_ref()
            .map(|policy| policy.current())
            .unwrap_or_default()
    }

    /// The facts as they stand now.
    fn facts_now(&self, facts: &ServiceFacts) -> ServiceFacts {
        let mut facts = facts.clone();
        if let Some(source) = &self.guest_version {
            facts.guest_version = source().filter(|version| !version.is_empty());
        }
        facts
    }

    /// Accepts connections until `stop` is set, serving each on its own thread. The accept
    /// waits with no time limit and the stop ends it at once; so does a listener that reports
    /// itself closed, and either ends with `Ok`.
    ///
    /// Any other failed accept is the listener's own (a client that left or could not be
    /// identified never reaches here): it could not take the next connection at all, most
    /// likely because the process ran out of handles or descriptors. The connection that came
    /// waits in the listener, so trying again at once fails again. The loop instead sleeps
    /// until one of the connections it serves ends and gives back what it held, then tries
    /// again ([`serve_clients`]). With none open, nothing it serves can give anything
    /// back: it returns the error, and the service ends with that failure.
    pub fn serve(
        self: Arc<Self>,
        listener: Box<dyn LocalListener>,
        stop: Stop,
    ) -> Result<(), TransportError> {
        // What the guest looks after while the service runs starts before the first connection.
        self.guest.serve(&self, &stop);
        let service = Arc::clone(&self);
        serve_clients(
            &mut PeerIgnoringListener(listener),
            |listener| listener.0.accept(None),
            &stop,
            &format!("{}-host-api", U::Subsystem::IDENTITY.desktop_id),
            move |connection, peer| service.serve_connection(connection, peer),
        )
    }

    /// Serves one client until it disconnects or breaks the protocol.
    pub fn serve_connection(&self, connection: Box<dyn Connection>, peer: Peer) {
        let who = format!("a client of {}", peer.user);
        let answer = |connection: Box<dyn Connection>, client: &str, request: Request| {
            if let Some(request::Body::WatchTasks(watch)) = &request.body {
                let window_manager = watch.window_manager;
                self.watch_tasks(connection, &peer, request.id, window_manager);
                return None;
            }
            if let Some(request::Body::StreamInput(_)) = request.body {
                self.stream_input(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchStatus(_)) = request.body {
                self.watch_status(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchNotices(_)) = request.body {
                self.watch_notices(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchPrintJobs(_)) = request.body {
                self.watch_print_jobs(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchLocation(_)) = request.body {
                self.watch_location(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::ServeBluetooth(_)) = request.body {
                self.serve_bluetooth(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::ServeSharedFolders(_)) = request.body {
                self.serve_shared_folders(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchGeocoding(_)) = request.body {
                self.watch_geocoding(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchWidgets(_)) = request.body {
                self.watch_widgets(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchAppAudio(_)) = request.body {
                self.watch_app_audio(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchLinks(_)) = request.body {
                self.watch_links(connection, &peer, request.id);
                return None;
            }
            if let Some(request::Body::WatchAccessibility(watch)) = &request.body {
                let target = AccessibilityTarget::of(watch.task_id, watch.widget_id);
                self.watch_accessibility(connection, &peer, request.id, target);
                return None;
            }
            // A picture of an app's window, and the window manager's part of it.
            let screenshot = match &request.body {
                Some(request::Body::TakeScreenshot(take)) => {
                    Some(self.take_screenshot(&peer, take))
                }
                Some(request::Body::AnswerCaptureFrame(answer)) => {
                    Some(self.answer_capture_frame(&peer, answer.clone()))
                }
                _ => None,
            };
            if let Some(body) = screenshot {
                let response = Response {
                    id: request.id,
                    body: Some(body),
                };
                return Some((connection, Some(response)));
            }
            match self.answer(&peer, client, request) {
                Answer::Answered(response) => Some((connection, Some(response))),
                // A request only the guest knows, which may take the connection for a stream
                // of its own.
                Answer::Guests(request) => {
                    let served = (self.guest).serve_request(self, connection, &peer, request);
                    served.map(|(connection, response)| (connection, Some(response)))
                }
            }
        };
        let (hello, wait) = (&self.hello, self.handshake_timeout);
        answer_requests(connection, hello, wait, &who, answer);
    }

    /// Answers a WatchTasks request with the tasks there are now, then sends every change
    /// until the client goes away.
    fn watch_tasks(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        window_manager: bool,
    ) {
        let watch = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => {
                self.keep_apps(&peer.user, android.as_ref());
                match android.watch_tasks() {
                    Some(watch) => Ok((watch, android)),
                    None => Err(error(
                        ErrorCode::Unavailable,
                        format!(
                            "this {} does not report its tasks",
                            U::Subsystem::IDENTITY.guest
                        ),
                    )),
                }
            }
        };
        let (watch, android) = match watch {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        // The list of tasks carries no pointer capture: a task that holds one is told right
        // after it, as the event that says so, before any change.
        let captures: Vec<_> = watch
            .current
            .iter()
            .filter(|event| matches!(event, GuestTaskEvent::PointerCapture { .. }))
            .cloned()
            .collect();
        // The window manager answers the keys a client presses; while none watches, a press is
        // refused at once. It counts from before its answer, so a press made once it has the
        // answer finds it.
        if window_manager {
            self.guest.window_manager_watching(&peer.user, true);
            self.captures.join(&peer.user);
            // The guest that keeps a window manager running hears that it is up, and below
            // that it went away, rather than asking about it on the clock.
            android.window_manager_watching(true);
        }
        let answer = Response {
            id,
            body: Some(response::Body::Tasks(tasks_to_wire(watch.current))),
        };
        let mut told = send(&mut *connection, Body::Response(answer)).is_ok();
        for capture in captures {
            told = told && send(&mut *connection, Body::TaskEvent(event_to_wire(capture))).is_ok();
        }
        if !told {
            if window_manager {
                self.guest.window_manager_watching(&peer.user, false);
                self.captures.leave(&peer.user);
                android.window_manager_watching(false);
            }
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches tasks",
            bell,
            |out| {
                pass_on(&events, |event| {
                    // Only a window manager shows windows to press keys in, to open for an
                    // app that was opened, or to read a picture from.
                    if matches!(
                        event,
                        GuestTaskEvent::WindowKeys(_)
                            | GuestTaskEvent::Launched { .. }
                            | GuestTaskEvent::CaptureFrame { .. }
                    ) && !window_manager
                    {
                        return true;
                    }
                    out.send(Body::TaskEvent(event_to_wire(event)))
                })
            },
            |_, _| {
                eprintln!(
                    "local API: a client of {} sent a frame on a connection that watches tasks; \
                     closing its connection",
                    peer.user
                );
                false
            },
        );
        // A press that waits for this window manager's answer gets none now.
        if window_manager {
            self.guest.window_manager_watching(&peer.user, false);
            self.captures.leave(&peer.user);
            android.window_manager_watching(false);
        }
    }

    /// Answers a StreamInput request, then passes every pointer, key and text event the client sends to
    /// its guest until the client goes away. Input to a guest that is not running is
    /// dropped: the window that sends it can do nothing better with it.
    /// Answers a WatchAccessibility request, then sends the task's tree and the answers to the
    /// client's actions as they come from the caller's guest, and passes each action the
    /// client sends to it, until the client goes away. Closing the connection ends the watch,
    /// so the guest stops reading the task's tree once no client watches it. A client may also
    /// say whether a screen reader listens (AccessibilityListening); one that sends anything
    /// else is disconnected. A desktop widget's tree (`target` a widget) is watched the same
    /// way.
    fn watch_accessibility(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        target: AccessibilityTarget,
    ) {
        let watch = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => {
                let watch = match target {
                    AccessibilityTarget::Task(task_id) => android.watch_accessibility(task_id),
                    AccessibilityTarget::Widget(widget_id) => {
                        android.watch_widget_accessibility(widget_id)
                    }
                };
                match watch {
                    Some(watch) => Ok((android, watch)),
                    None => Err(error(
                        ErrorCode::Unavailable,
                        format!(
                            "this {} does not export its accessibility tree",
                            U::Subsystem::IDENTITY.guest
                        ),
                    )),
                }
            }
        };
        let (android, mut watch) = match watch {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // the guest's trees go to the client as they come, on the stream's sending thread, while
        // this one waits for the client's actions: a focus move then reaches the screen reader
        // with no wait at all.
        let user = peer.user.clone();
        let updates = std::mem::replace(&mut watch.updates, dsx_protocol::queue::channel().1);
        let bell = Bell::new();
        updates.ring(&bell);
        let mut trace = FocusTrace::new();
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches an accessibility tree",
            bell,
            |out| {
                pass_on(&updates, |update| {
                    trace_focus(&mut trace, &update, target, &user);
                    out.send(client_body(update))
                })
            },
            |frame, out| {
                let action = match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::AccessibilityAction(action)),
                    }) => ActionRequest::from_host_api(action),
                    Ok(Envelope {
                        body: Some(Body::AccessibilityListening(listening)),
                    }) => {
                        watch.set_listening(listening.listening);
                        return true;
                    }
                    _ => Err("something other than an action arrived".to_string()),
                };
                let action = match action {
                    Ok(action) => action,
                    Err(why) => {
                        eprintln!(
                            "local API: a client of {} broke the accessibility watch of \
                             {target} ({why}); closing its connection",
                            peer.user
                        );
                        return false;
                    }
                };
                let request_id = action.request_id;
                let sent = match target {
                    AccessibilityTarget::Task(task_id) => {
                        android.accessibility_action(task_id, &action)
                    }
                    AccessibilityTarget::Widget(widget_id) => {
                        android.widget_accessibility_action(widget_id, &action)
                    }
                };
                let Err(error) = sent else {
                    return true;
                };
                let why = match error {
                    TaskRequestError::NotRunning(why) | TaskRequestError::Failed(why) => why,
                };
                let result = ActionResult {
                    request_id,
                    outcome: Err(why),
                };
                // The answer goes through the same sender as the trees, so the two never write
                // to the connection at once.
                out.send(Body::AccessibilityActionResult(result.to_host_api()))
            },
        );
    }

    /// Answers a WatchLinks request, then sends each web link the caller's guest opens until
    /// the client goes away. A client that sends anything on this connection is disconnected.
    fn watch_links(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watch = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_links().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} does not send its links",
                        U::Subsystem::IDENTITY.guest
                    ),
                )
            }),
        };
        let links = match watch {
            Ok(links) => links,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        links.ring(&bell);
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "carries links",
            bell,
            |out| {
                pass_on(&links, |url| {
                    out.send(Body::OpenLink(types::OpenLink { url }))
                })
            },
            |_, _| {
                eprintln!(
                    "local API: a client of {} sent a frame on a connection that carries links; \
                     closing its connection",
                    peer.user
                );
                false
            },
        );
    }

    fn stream_input(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        // Said once per run of failures, not once per event.
        let mut failing = false;
        // What this stream has left down, which the guest drops when the stream ends.
        let mut pointers = StreamPointers::default();
        while let Ok(frame) = connection.recv(None) {
            let event = match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::PointerEvent(event)),
                }) => PointerEvent::from_wire(&event)
                    .map(InputEvent::Pointer)
                    .map_err(|why| format!("dropped a pointer event: {why}")),
                Ok(Envelope {
                    body: Some(Body::KeyEvent(event)),
                }) => KeyEvent::from_wire(&event)
                    .map(InputEvent::Key)
                    .map_err(|why| format!("dropped a key event: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeComposition(composition)),
                }) => ImeEvent::from_wire_composition(&composition)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a composition: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeCommit(commit)),
                }) => ImeEvent::from_wire_commit(&commit)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped committed text: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeDeleteSurrounding(delete)),
                }) => ImeEvent::from_wire_delete(&delete)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a deletion: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeSetSelection(selection)),
                }) => ImeEvent::from_wire_selection(&selection)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a selection: {why}")),
                Ok(Envelope {
                    body: Some(Body::ImeSetComposingRegion(region)),
                }) => ImeEvent::from_wire_composing_region(&region)
                    .map(InputEvent::Ime)
                    .map_err(|why| format!("dropped a composing region: {why}")),
                Ok(Envelope {
                    body: Some(Body::CapturedPointer(pointer)),
                }) => CaptureInput::from_wire_pointer(&pointer)
                    .map(InputEvent::Capture)
                    .map_err(|why| format!("dropped a captured mouse: {why}")),
                Ok(Envelope {
                    body: Some(Body::PointerCapture(capture)),
                }) => CaptureInput::from_wire_capture(&capture)
                    .map(InputEvent::Capture)
                    .map_err(|why| format!("dropped a pointer capture: {why}")),
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than input on a \
                         connection that streams input; closing its connection",
                        peer.user
                    );
                    connection.close();
                    break;
                }
                Err(error) => {
                    eprintln!(
                        "local API: a client of {} sent an unreadable frame ({error}); \
                         closing its connection",
                        peer.user
                    );
                    connection.close();
                    break;
                }
            };
            match &event {
                Ok(InputEvent::Pointer(event)) => pointers.saw(event),
                Ok(InputEvent::Capture(event)) => pointers.saw_capture(event),
                _ => {}
            }
            let outcome = event.and_then(|event| match event {
                InputEvent::Pointer(event) => android.pointer(&event).map_err(|why| {
                    format!(
                        "pointer input did not reach {}: {why}",
                        U::Subsystem::IDENTITY.guest
                    )
                }),
                InputEvent::Key(event) => android.key(&event).map_err(|why| {
                    format!(
                        "key input did not reach {}: {why}",
                        U::Subsystem::IDENTITY.guest
                    )
                }),
                InputEvent::Ime(event) => android.ime(&event).map_err(|why| {
                    format!(
                        "text input did not reach {}: {why}",
                        U::Subsystem::IDENTITY.guest
                    )
                }),
                // The channel has no message for one: the guest's windows send key events.
                InputEvent::Seat(_) => {
                    Err("a key by its place came to a guest that takes key events".into())
                }
                InputEvent::Capture(event) => android.captured(&event).map_err(|why| {
                    format!(
                        "pointer capture input did not reach {}: {why}",
                        U::Subsystem::IDENTITY.guest
                    )
                }),
            });
            match outcome {
                Ok(()) => failing = false,
                Err(why) => {
                    if !failing {
                        eprintln!("local API: {}: {why}", peer.user);
                    }
                    failing = true;
                }
            }
        }
        // The window that streamed this input is gone or lost its connection: a finger, a
        // mapped key's touch, a mouse press or a hover it left would otherwise stay in the guest
        // and keep every later press of the same kind from starting.
        let ended = pointers.ended();
        if !ended.is_empty() {
            eprintln!(
                "local API: a client of {} stopped streaming input with {} pointer(s) down or \
                 hovering; {} drops them",
                peer.user,
                ended.len(),
                U::Subsystem::IDENTITY.guest
            );
        }
        for event in ended {
            if let Err(why) = android.pointer(&event) {
                eprintln!(
                    "local API: {}: could not tell {} to drop a pointer: {why}",
                    peer.user,
                    U::Subsystem::IDENTITY.guest
                );
            }
        }
        // A window that held the pointer for an app's pointer capture can no longer let it go:
        // the guest ends the capture, so the app is told and gives the mouse back.
        for release in pointers.ended_captures() {
            if let Err(why) = android.captured(&release) {
                eprintln!(
                    "local API: {}: could not tell {} to end a pointer capture: {why}",
                    peer.user,
                    U::Subsystem::IDENTITY.guest
                );
            }
        }
    }
}

impl<U: ?Sized + UserGuest + 'static> ApiService<U> {
    /// Answers a WatchLocation request, then tells the client each time its guest starts or
    /// stops wanting the location, and passes the positions and statuses the client sends to
    /// its guest, until the client goes away. A position that is not on Earth is dropped,
    /// and so is a frame that cannot be read; anything else the client sends closes the
    /// connection.
    fn watch_location(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_location() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} takes no location from the host",
                        U::Subsystem::IDENTITY.guest
                    ),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "carries the location",
            bell,
            |out| {
                pass_on(&watch, |wanted| {
                    out.send(Body::LocationWanted(wanted.to_host_api()))
                })
            },
            |frame, _| {
                match decode(&frame) {
                    Ok(Envelope {
                        body: Some(Body::LocationFix(fix)),
                    }) => match Fix::from_host_api(&fix) {
                        Ok(fix) => android.host_location(LocationEvent::Fix(fix)),
                        Err(why) => eprintln!(
                            "local API: dropped a location from a client of {}: {why}",
                            peer.user
                        ),
                    },
                    Ok(Envelope {
                        body: Some(Body::LocationStatus(status)),
                    }) => match LocationEvent::from_host_api_status(&status) {
                        Ok(event) => android.host_location(event),
                        Err(why) => eprintln!(
                            "local API: dropped a location status from a client of {}: {why}",
                            peer.user
                        ),
                    },
                    Ok(_) => {
                        eprintln!(
                            "local API: a client of {} sent something other than a location on \
                             a connection that carries the location; closing its connection",
                            peer.user
                        );
                        return false;
                    }
                    Err(error) => {
                        eprintln!(
                            "local API: a client of {} sent an unreadable frame on a connection \
                             that carries the location ({error}); dropping it",
                            peer.user
                        );
                    }
                }
                true
            },
        );
    }

    /// Answers a ServeBluetooth request, then passes the Bluetooth messages of the client's
    /// the guest to it and its messages to the guest, until the client goes away. What it had
    /// not answered then fails in the guest, and what it had open is lost there. A frame that
    /// cannot be read is dropped; one the host never sends closes the connection.
    fn serve_bluetooth(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let served = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.serve_bluetooth() {
                Some(served) => Ok((android, served)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} takes no Bluetooth from the host",
                        U::Subsystem::IDENTITY.guest
                    ),
                )),
            },
        };
        let (android, served) = match served {
            Ok(served) => served,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_ok() {
            carry_bluetooth(connection, peer, &*android, &served);
        }
        android.bluetooth_server_gone(served.id);
    }

    /// Answers a ServeSharedFolders request, then tells the client which of the user's folders are
    /// shared, now and each time their settings are saved, and takes what it says became of them,
    /// until it goes away or another client serves them. The folders go with it.
    fn serve_shared_folders(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let held = match self.guests.guest(&peer.user) {
            Err(why) => Err(why),
            Ok(android) => match android.held_folders() {
                Some(folders) => Ok((android, folders)),
                None => Err(format!(
                    "this computer opens the folders shared with this {} itself",
                    U::Subsystem::IDENTITY.guest
                )),
            },
        };
        let (android, folders) = match held {
            Ok(held) => held,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        let holder = folders.hold(&bell);
        android.held_folders_changed();
        let mut told = None;
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "serves the shared folders",
            bell,
            |out| {
                let Some((save, wanted)) = folders.wanted(holder) else {
                    return false;
                };
                if told == Some(save) {
                    return true;
                }
                told = Some(save);
                out.send(Body::SharedFoldersWanted(types::SharedFoldersWanted {
                    folders: wanted,
                }))
            },
            |frame, _| match decode(&frame) {
                Ok(Envelope {
                    body: Some(Body::SharedFolderStates(states)),
                }) => {
                    if folders.told(holder, states_from_wire(states.folders)) {
                        android.held_folders_changed();
                    }
                    true
                }
                Ok(_) => {
                    eprintln!(
                        "local API: a client of {} sent something other than the state of its \
                         folders on a connection that serves them; closing its connection",
                        peer.user
                    );
                    false
                }
                Err(error) => {
                    eprintln!(
                        "local API: a client of {} sent an unreadable frame on a connection that \
                         serves the shared folders ({error}); dropping it",
                        peer.user
                    );
                    true
                }
            },
        );
        if folders.gone(holder) {
            android.held_folders_changed();
        }
    }

    /// Answers a WatchStatus request, then tells the client the state of its guest, why it
    /// last stopped and its VM, at once and again each time one of them changes, and that
    /// settings were saved each time they are. Nothing is sent, and nothing wakes, while none
    /// of that changes: the session rings the stream's bell where it changes state, and a
    /// save rings it too. The client sends nothing more: anything it sends closes the
    /// connection, except a frame that cannot be read, which is dropped.
    fn watch_status(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(error(ErrorCode::Unavailable, why)),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        // Followed before the first read, so a change made while it is read rings again.
        android.ring_on_status_change(&bell);
        let saves = Arc::clone(&self.settings_saves);
        saves.bells.add(bell.clone());
        let mut told: Option<crate::status::StatusNow<U::Subsystem>> = None;
        let mut saves_told = saves.count();
        // What the guest reports with its own settings may change though nobody saves them.
        let mut guest_told = self.guest.watched_settings(self, &peer.user);
        let mut versions_told = self.guest.versions_now(self, peer);
        // The network comes with the settings, and changes with the host's.
        let mut network_told = android.network();
        // So does what became of the user's shared folders.
        let folders_now = || android.held_folders().map(|folders| folders.states());
        let mut folders_told = folders_now();
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches the status",
            bell,
            |out| {
                let now = status_now(&*android);
                if told.as_ref() != Some(&now) {
                    if !out.send(Body::StatusChange(now.to_wire())) {
                        return false;
                    }
                    told = Some(now);
                }
                let saved = saves.count();
                let guest = self.guest.watched_settings(self, &peer.user);
                let network = android.network();
                let folders = folders_now();
                if saved != saves_told
                    || guest != guest_told
                    || network != network_told
                    || folders != folders_told
                {
                    if !out.send(Body::SettingsChanged(types::SettingsChanged {})) {
                        return false;
                    }
                    saves_told = saved;
                    guest_told = guest;
                    network_told = network;
                    folders_told = folders;
                }
                let versions = self.guest.versions_now(self, peer);
                if versions != versions_told {
                    if !out.send(Body::AndroidVersionsChanged(
                        types::AndroidVersionsChanged {},
                    )) {
                        return false;
                    }
                    versions_told = versions;
                }
                true
            },
            |frame, _| nothing_expected(&frame, peer, "watches the status"),
        );
    }

    /// Answers a WatchNotices request, then tells the client each notice of its guest that comes or
    /// goes, and hears the user's answers, until the client goes away. The notices stay for the
    /// next client.
    fn watch_notices(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let guest = U::Subsystem::IDENTITY.guest;
        let board = self.guests.guest(&peer.user).and_then(|android| {
            let none = || format!("this {guest} tells the user nothing this way");
            android.notices().ok_or_else(none)
        });
        let body = match &board {
            Ok(_) => response::Body::Done(types::Done {}),
            Err(why) => error(ErrorCode::Unavailable, why.clone()),
        };
        let answer = Response {
            id,
            body: Some(body),
        };
        let sent = send(&mut *connection, Body::Response(answer));
        let (Ok(board), Ok(())) = (board, sent) else {
            return;
        };
        let bell = Bell::new();
        board.ring_on_change(&bell);
        let mut told = crate::notices::Told::default();
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches the notices",
            bell,
            |out| told.tell(&board, out),
            |frame, _| match crate::notices::hear(&board, &frame) {
                Ok(()) => true,
                Err(why) => {
                    eprintln!(
                        "local API: a client of {} sent {why} on a connection that watches the \
                         notices; closing its connection",
                        peer.user
                    );
                    false
                }
            },
        );
    }

    /// Answers a WatchPrintJobs request, then passes the print jobs of the client's guest to
    /// it until the client goes away: each job an app starts as its offer, each document its
    /// layouts make (in pieces, or as its place in the memory the guest shares for print
    /// documents), each layout the app could not make, and each job withdrawn. The client sends
    /// nothing more: anything it sends closes the connection, except a frame that cannot be read,
    /// which is dropped. A job whose offer or document cannot be sent fails in the guest, so the
    /// app does not wait for an answer that never comes. Once the watch ends, every document it gave
    /// in the shared memory is released: a client that went away reads none of them any more.
    fn watch_print_jobs(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_print_jobs() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} does not print on the host",
                        U::Subsystem::IDENTITY.guest
                    ),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches print jobs",
            bell,
            |out| {
                pass_on(&watch, |event| {
                    let job_id = event.job_id();
                    let sent = match event {
                        PrintEvent::Job(request) => {
                            out.send(Body::PrintJobOffer(types::PrintJobOffer {
                                job_id: request.job_id,
                                package_name: request.package_name,
                                app_label: request.app_label,
                                document_name: request.document_name,
                            }))
                        }
                        PrintEvent::Document(document) => send_print_document(out, &document),
                        PrintEvent::LayoutFailed {
                            job_id,
                            layout_id,
                            why,
                        } => out.send(Body::PrintJobLayoutFailed(types::PrintJobLayoutFailed {
                            job_id,
                            layout_id,
                            message: why,
                        })),
                        PrintEvent::Withdrawn { job_id } => {
                            return out
                                .send(Body::PrintJobWithdrawn(types::PrintJobWithdrawn { job_id }))
                        }
                    };
                    if !sent {
                        let _ = android.print_result(
                            job_id,
                            &PrintOutcome::Failed(
                                "the desktop session that was to print it went away".into(),
                            ),
                        );
                    }
                    sent
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches print jobs"),
        );
    }

    /// Answers a WatchGeocoding request, then passes the address lookups of the client's
    /// the guest to it until the client goes away. The client sends nothing more: anything it
    /// sends closes the connection, except a frame that cannot be read, which is dropped. A
    /// lookup that cannot be sent is answered as refused, so the app does not wait for an
    /// answer that never comes.
    fn watch_geocoding(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => match android.watch_geocoding() {
                Some(watch) => Ok((android, watch)),
                None => Err(error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} does not look addresses up on the host",
                        U::Subsystem::IDENTITY.guest
                    ),
                )),
            },
        };
        let (android, watch) = match watched {
            Ok(watched) => watched,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::Done(types::Done {})),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.ring(&bell);
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches address lookups",
            bell,
            |out| {
                pass_on(&watch, |query| {
                    let query_id = query.query_id;
                    if out.send(Body::GeocodeQuery(query.to_host_api())) {
                        return true;
                    }
                    let outcome: GeocodeOutcome = Err(geocode::GeocodeError::new(
                        geocode::GeocodeErrorKind::Refused,
                        "the desktop session that was to look it up went away",
                    ));
                    let _ = android.geocode_result(query_id, &outcome);
                    false
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches address lookups"),
        );
    }

    /// Passes what a lookup found to the caller's guest.
    fn report_geocode(&self, peer: &Peer, report: types::ReportGeocode) -> response::Body {
        let query_id = report.query_id;
        let outcome = match geocode::outcome_from_host_api(report) {
            Ok(outcome) => outcome,
            Err(why) => return error(ErrorCode::UnknownRequest, why),
        };
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.geocode_result(query_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            // The app that asked has gone with its guest; nothing waits for the answer.
            Err(TaskRequestError::NotRunning(_)) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes a print dialog's layout to the app of the caller's guest that prints the job.
    fn lay_out_print_job(&self, peer: &Peer, layout: types::LayOutPrintJob) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let (job_id, layout_id) = (layout.job_id, layout.layout_id);
        match android.lay_out_print_job(job_id, layout_id, &layout_from_wire(layout)) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Passes what became of a print job to the caller's guest.
    fn report_print_job(&self, peer: &Peer, report: types::ReportPrintJob) -> response::Body {
        let outcome = match types::PrintOutcome::try_from(report.outcome) {
            Ok(types::PrintOutcome::Printed) => PrintOutcome::Printed,
            Ok(types::PrintOutcome::Canceled) => PrintOutcome::Canceled,
            Ok(types::PrintOutcome::Failed) => PrintOutcome::Failed(report.message),
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a print job is printed, canceled or failed".into(),
                )
            }
        };
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.print_result(report.job_id, &outcome) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// The placements the service keeps for `user`. A broken store is logged and read as
    /// empty, so widgets still show, at default places.
    fn placements_of(&self, user: &str) -> std::collections::BTreeMap<i32, Placement> {
        // A stack that lost widgets while nothing watched (the guest forgot them) is made whole
        // again: one left alone is a plain widget, and a stack always shows one. That is read
        // and kept in one step, so it never undoes a change another request kept meanwhile.
        self.placements
            .update(user, &mut made_whole)
            .unwrap_or_else(|why| {
                eprintln!("widgets: {why}; placing the widgets of {user} afresh");
                Default::default()
            })
    }

    /// The widget with its placement: the one kept for it, brought up to date with what the
    /// widget allows and needs now ([`widgets::refreshed_placement`]), else a new one. Either
    /// is kept.
    fn placed(
        &self,
        user: &str,
        widget_id: i32,
        provider: WidgetProvider,
        kept: &mut std::collections::BTreeMap<i32, Placement>,
    ) -> Widget {
        let placement = match kept.get(&widget_id) {
            Some(placement) => {
                let refreshed = widgets::refreshed_placement(&provider, *placement);
                if refreshed == *placement {
                    refreshed
                } else {
                    eprintln!(
                        "widgets: widget {widget_id} ({}) goes from {}x{} dp to {}x{} dp, as \
                         it allows and needs now",
                        provider.provider,
                        placement.width_dp,
                        placement.height_dp,
                        refreshed.width_dp,
                        refreshed.height_dp
                    );
                    // Brought up to date from what is kept at that moment, so a stack change
                    // kept since `kept` was read is not undone.
                    let now = self.placements.update(user, &mut |all| {
                        let mut changes = made_whole(all);
                        if let Some(placement) = widget_stacks::normalized(all).get(&widget_id) {
                            let refreshed = widgets::refreshed_placement(&provider, *placement);
                            if refreshed != *placement {
                                changes.insert(widget_id, Some(refreshed));
                            }
                        }
                        changes
                    });
                    let refreshed = match now {
                        Ok(now) => now.get(&widget_id).copied().unwrap_or(refreshed),
                        Err(why) => {
                            eprintln!("widgets: the size of widget {widget_id} is not kept: {why}");
                            refreshed
                        }
                    };
                    kept.insert(widget_id, refreshed);
                    refreshed
                }
            }
            None => {
                let others: Vec<Placement> = kept.values().copied().collect();
                let first = widgets::default_placement(&provider, &others);
                // Another request may have placed it meanwhile (a widget added to a stack);
                // that placement stands.
                let placement = self
                    .placements
                    .set_new(user, widget_id, first)
                    .unwrap_or_else(|why| {
                        eprintln!("widgets: the place of widget {widget_id} is not kept: {why}");
                        first
                    });
                kept.insert(widget_id, placement);
                placement
            }
        };
        Widget {
            widget_id,
            provider,
            placement,
        }
    }

    /// The widgets of the caller's guest with their placements.
    fn list_widgets(&self, peer: &Peer) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let mut kept = self.placements_of(&peer.user);
        let remembered = kept.len() as u32;
        let widgets = android
            .widgets()
            .into_iter()
            .map(|(id, provider)| widget_to_wire(self.placed(&peer.user, id, provider, &mut kept)))
            .collect();
        response::Body::Widgets(types::Widgets {
            widgets,
            remembered,
        })
    }

    /// Answers a WatchWidgets request with the widgets there are now, then passes every change
    /// to them until the client goes away. The client sends nothing more.
    fn watch_widgets(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_widgets().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} does not host widgets",
                        U::Subsystem::IDENTITY.guest
                    ),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let mut kept = self.placements_of(&peer.user);
        let remembered = kept.len() as u32;
        let mut current = Vec::new();
        let mut frames = Vec::new();
        for event in watch.current {
            match event {
                WidgetEvent::Placed(widget) => current.push(widget_to_wire(self.placed(
                    &peer.user,
                    widget.widget_id,
                    widget.provider,
                    &mut kept,
                ))),
                WidgetEvent::Frame(frame) => frames.push(frame),
                WidgetEvent::Removed { .. } | WidgetEvent::Listed(_) => {}
            }
        }
        let answer = Response {
            id,
            body: Some(response::Body::Widgets(types::Widgets {
                widgets: current,
                remembered,
            })),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        for frame in frames {
            if send(&mut *connection, frame_to_wire(frame)).is_err() {
                return;
            }
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches widgets",
            bell,
            |out| loop {
                let event = match events.try_recv() {
                    Ok(event) => event,
                    Err(TryRecvError::Empty) => return true,
                    Err(TryRecvError::Disconnected) => return false,
                };
                let body = match event {
                    WidgetEvent::Placed(widget) => {
                        let mut kept = self.placements_of(&peer.user);
                        Body::WidgetEvent(types::WidgetEvent {
                            body: Some(types::widget_event::Body::Placed(widget_to_wire(
                                self.placed(
                                    &peer.user,
                                    widget.widget_id,
                                    widget.provider,
                                    &mut kept,
                                ),
                            ))),
                        })
                    }
                    WidgetEvent::Frame(frame) => frame_to_wire(frame),
                    WidgetEvent::Removed { widget_id } => {
                        match self.guests.guest(&peer.user) {
                            Ok(android) => {
                                self.forget_widget(&peer.user, android.as_ref(), widget_id)
                            }
                            Err(_) => {
                                if let Err(why) = self.placements.remove(&peer.user, widget_id) {
                                    eprintln!(
                                        "widgets: the place of removed widget {widget_id} stays \
                                         kept: {why}"
                                    );
                                }
                            }
                        }
                        Body::WidgetEvent(types::WidgetEvent {
                            body: Some(types::widget_event::Body::Removed(types::WidgetRemoved {
                                widget_id,
                            })),
                        })
                    }
                    WidgetEvent::Listed(ids) => {
                        // The places of the widgets the guest no longer has are forgotten, and the
                        // stacks they leave made whole, in one step.
                        let kept = self.placements.update(&peer.user, &mut |all| {
                            let mut left = all.clone();
                            left.retain(|widget_id, _| ids.contains(widget_id));
                            let mut keep = made_whole(&left);
                            for widget_id in all.keys().filter(|id| !ids.contains(id)) {
                                keep.insert(*widget_id, None);
                            }
                            keep
                        });
                        if let Err(why) = kept {
                            eprintln!(
                                "widgets: the places of widgets {} no longer has stay \
                                 kept: {why}",
                                U::Subsystem::IDENTITY.guest
                            );
                        }
                        continue;
                    }
                };
                if !out.send(body) {
                    return false;
                }
            },
            |frame, _| nothing_expected(&frame, peer, "watches widgets"),
        );
    }

    fn open_app_settings(
        &self,
        peer: &Peer,
        package: &str,
        page: AppSettingsPage,
    ) -> response::Body {
        if !package.is_empty() && !self.guest.valid_app_name(package) {
            return not_a_package(package);
        }
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.open_app_settings_page(Some(package).filter(|p| !p.is_empty()), page) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Shows `user`'s apps as their guest last listed them until it lists them again, and
    /// keeps every list it gives from now on, so the apps can be shown and set up while it is
    /// stopped, even after the host restarted. A service that keeps no settings keeps no list.
    fn keep_apps(&self, user: &str, android: &U) {
        let Some((store, _facts)) = &self.settings else {
            return;
        };
        let reader = Arc::clone(store);
        let reader_user = user.to_string();
        let kept: dsx_window::tasks::KeptApps<AppOf<U>> =
            Box::new(move || match reader.last_apps(&reader_user) {
                Ok(apps) => apps.unwrap_or_default(),
                Err(why) => {
                    eprintln!(
                        "{}: the kept list of apps is not used: {why}",
                        U::Subsystem::IDENTITY.desktop_id
                    );
                    Vec::new()
                }
            });
        let writer = Arc::clone(store);
        let writer_user = user.to_string();
        let keeper: dsx_window::tasks::InstalledKeeper<AppOf<U>> =
            Arc::new(move |apps: &[AppOf<U>]| {
                if let Err(why) = writer.set_last_apps(&writer_user, apps) {
                    eprintln!(
                        "{}: the list of apps is not kept: {why}",
                        U::Subsystem::IDENTITY.desktop_id
                    );
                }
            });
        android.keep_installed(kept, keeper);
    }

    fn drag_out(&self, peer: &Peer, out: types::DragOut) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if !(out.x.is_finite() && out.y.is_finite()) {
            return error(
                ErrorCode::UnknownRequest,
                "a drag leaves a window at a place on it".to_string(),
            );
        }
        match android.drag_out(DragOut {
            task_id: out.task_id,
            x: out.x,
            y: out.y,
            tool: out.tool,
            pointer_id: out.pointer_id,
        }) {
            Ok(offer) => response::Body::DragOffer(match offer {
                Some(offer) => types::DragOffer {
                    drag_id: offer.drag_id,
                    items: offer.items.iter().map(DragItem::to_wire).collect(),
                },
                None => types::DragOffer::default(),
            }),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn read_drag(&self, peer: &Peer, read: types::ReadDrag) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.read_drag(DragRead {
            drag_id: read.drag_id,
            item: read.item,
            offset: read.offset,
            length: read.length.clamp(1, drag::READ_BYTES),
        }) {
            Ok(chunk) => response::Body::DragData(types::DragData {
                data: chunk.data,
                end: chunk.end,
            }),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn end_drag(&self, peer: &Peer, end: types::EndDrag) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.end_drag(end.drag_id, end.dropped) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn widget_providers(&self, peer: &Peer, list: types::ListWidgetProviders) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let gallery = if list.lazy_previews {
            android.widget_gallery(true)
        } else {
            android.widget_providers().map(|providers| WidgetGallery {
                providers,
                app_icons: Vec::new(),
            })
        };
        match gallery {
            Ok(gallery) => response::Body::WidgetProviders(types::WidgetProviders {
                providers: gallery.providers.iter().map(provider_to_wire).collect(),
                app_icons: gallery.app_icons.iter().map(app_icon_to_wire).collect(),
            }),
            Err(WidgetError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => error(ErrorCode::WidgetRefused, why),
        }
    }

    fn widget_previews(&self, peer: &Peer, get: types::GetWidgetPreviews) -> response::Body {
        if get.providers.len() > widgets::MAX_PREVIEWS_ASKED {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{} previews were asked for at once; ask for at most {}",
                    get.providers.len(),
                    widgets::MAX_PREVIEWS_ASKED
                ),
            );
        }
        if let Some(bad) = get
            .providers
            .iter()
            .find(|provider| !widgets::valid_provider_name(provider))
        {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a widget's name; list the widgets to see them",
                    bad.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.widget_previews(&get.providers) {
            Ok(previews) => response::Body::WidgetPreviews(types::WidgetPreviews {
                previews: widgets::previews_in_asked_order(
                    &widgets::previews_to_ask(&get.providers),
                    previews,
                )
                .iter()
                .map(preview_to_wire)
                .collect(),
            }),
            Err(WidgetError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => error(ErrorCode::WidgetRefused, why),
        }
    }

    fn add_widget(&self, peer: &Peer, add: types::AddWidget) -> response::Body {
        if !widgets::valid_provider_name(&add.provider) {
            return error(
                ErrorCode::UnknownRequest,
                format!(
                    "{:?} is not a widget's name; list the widgets to see them",
                    add.provider.chars().take(80).collect::<String>()
                ),
            );
        }
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let widget_id = match android.add_widget(&add.provider) {
            Ok(widget_id) => widget_id,
            Err(WidgetError::NotRunning(why)) => return error(ErrorCode::NotRunning, why),
            Err(WidgetError::Refused(why)) => return error(ErrorCode::WidgetRefused, why),
        };
        let provider = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
            .unwrap_or_else(|| WidgetProvider {
                provider: add.provider.clone(),
                ..WidgetProvider::default()
            });
        let mut kept = self.placements_of(&peer.user);
        eprintln!(
            "widgets: {} placed widget {widget_id} ({})",
            peer.user, add.provider
        );
        let placed = self.placed(&peer.user, widget_id, provider.clone(), &mut kept);
        if add.stack_with <= 0 {
            return response::Body::Widget(widget_to_wire(placed));
        }
        // Added for a widget stack: it joins, or, when it cannot take the stack's size, goes
        // again, as the user did not ask for it on its own.
        let mut providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        providers.entry(widget_id).or_insert(provider);
        let joined = self.change_stack(
            &peer.user,
            android.as_ref(),
            &providers,
            widget_id,
            widget_stacks::StackChange::Join {
                onto: add.stack_with,
            },
        );
        match joined {
            Ok(changes) => {
                eprintln!(
                    "widgets: widget {widget_id} joins the stack of widget {}",
                    add.stack_with
                );
                let placed = Widget {
                    placement: changes.get(&widget_id).copied().unwrap_or(placed.placement),
                    ..placed
                };
                response::Body::Widget(widget_to_wire(placed))
            }
            Err(why) => {
                eprintln!("widgets: {why}; removing widget {widget_id} again");
                if let Err(gone) = self.placements.remove(&peer.user, widget_id) {
                    eprintln!("widgets: the place of widget {widget_id} stays kept: {gone}");
                }
                if let Err(stays) = android.remove_widget(widget_id) {
                    eprintln!("widgets: widget {widget_id} stays placed: {stays:?}");
                }
                error(ErrorCode::WidgetRefused, why.to_string())
            }
        }
    }

    fn remove_widget(&self, peer: &Peer, widget_id: i32) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let known = android.widgets().iter().any(|(id, _)| *id == widget_id);
        let kept = self.placements_of(&peer.user).contains_key(&widget_id);
        if !known && !kept {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {widget_id}"),
            );
        }
        self.forget_widget(&peer.user, android.as_ref(), widget_id);
        if !known {
            return response::Body::Done(types::Done {});
        }
        match android.remove_widget(widget_id) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn reconfigure_widget(&self, peer: &Peer, widget_id: i32) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let Some(provider) = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
        else {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {widget_id}"),
            );
        };
        if !provider.reconfigurable {
            return error(
                ErrorCode::WidgetRefused,
                format!(
                    "the widget {widget_id} ({}) cannot be set up again; its app offers no settings for it",
                    provider.provider
                ),
            );
        }
        eprintln!(
            "widgets: {} opens the settings of widget {widget_id} ({})",
            peer.user, provider.provider
        );
        if let Err(why) = android.reconfigure_widget(widget_id) {
            return match why {
                WidgetError::NotRunning(why) => error(ErrorCode::NotRunning, why),
                WidgetError::Refused(why) => error(ErrorCode::WidgetRefused, why),
            };
        }
        let provider = android
            .widgets()
            .into_iter()
            .find(|(id, _)| *id == widget_id)
            .map(|(_, provider)| provider)
            .unwrap_or(provider);
        let mut kept = self.placements_of(&peer.user);
        response::Body::Widget(widget_to_wire(
            self.placed(&peer.user, widget_id, provider, &mut kept),
        ))
    }

    fn place_widget(&self, peer: &Peer, place: types::PlaceWidget) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        let Some(provider) = providers.get(&place.widget_id) else {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {}", place.widget_id),
            );
        };
        let asked = place.placement.unwrap_or_default();
        let (width_dp, height_dp) = widgets::clamp_size(provider, asked.width_dp, asked.height_dp);
        // Decided from the placements kept at that moment and kept in the same step, so no
        // other request reads the stack half moved or keeps a placement in between.
        let mut decided = (None, std::collections::BTreeMap::new(), Vec::new());
        let kept = self.placements.update(&peer.user, &mut |stored| {
            let all = widget_stacks::normalized(stored);
            let kept = all.get(&place.widget_id).copied();
            let stacked = kept.and_then(|kept| kept.stack);
            let placement = widgets::reported_placement(
                kept,
                Placement {
                    x: asked.x,
                    y: asked.y,
                    width_dp,
                    height_dp,
                    resized: false,
                    stack: stacked,
                },
            );
            let (changes, members) = match stacked {
                // The widget a stack shows takes its stack with it; a hidden one keeps the
                // stack's place and size, whatever its window says.
                Some(slot) => (
                    widget_stacks::follow(&all, &providers, place.widget_id, placement),
                    widget_stacks::members(&all, slot.id),
                ),
                None => (
                    std::collections::BTreeMap::from([(place.widget_id, placement)]),
                    Vec::new(),
                ),
            };
            let keep = made_whole_with(stored, &changes);
            decided = (stacked, changes, members);
            keep
        });
        if let Err(why) = kept {
            eprintln!(
                "widgets: the place of widget {} is not kept: {why}",
                place.widget_id
            );
        }
        let (stacked, changes, members) = decided;
        let mut drawn_at_this_size = vec![place.widget_id];
        if let Some(slot) = stacked {
            // The window that reported hears of its own placement only when the stack kept it
            // to another size.
            let announce: Vec<i32> = changes
                .iter()
                .filter(|(widget_id, changed)| {
                    **widget_id != place.widget_id
                        || (changed.width_dp, changed.height_dp) != (width_dp, height_dp)
                })
                .map(|(widget_id, _)| *widget_id)
                .collect();
            if !announce.is_empty() {
                android.announce_widgets(&announce);
            }
            if !slot.shown {
                return response::Body::Done(types::Done {});
            }
            // Every widget of the stack is drawn at its size, the hidden ones too, so the one
            // the stack shows next is ready at once.
            drawn_at_this_size = members;
        }
        if place.width == 0 || place.height == 0 {
            return response::Body::Done(types::Done {});
        }
        let size = WidgetSize::of_pixels_in(
            &U::Subsystem::DISPLAY_MODEL,
            place.width,
            place.height,
            place.density_dpi,
        );
        for widget_id in drawn_at_this_size {
            match android.resize_widget(widget_id, size) {
                Ok(()) => {}
                Err(TaskRequestError::NotRunning(why)) => return error(ErrorCode::NotRunning, why),
                Err(TaskRequestError::Failed(why)) => return error(ErrorCode::Unavailable, why),
            }
        }
        response::Body::Done(types::Done {})
    }

    /// Makes `change` to the stack of `widget_id` among `user`'s widgets, whose descriptions
    /// `providers` holds, keeps the placements it changes and tells every watch of them. It
    /// returns those placements, or why the change cannot be made.
    ///
    /// The change is decided from the placements kept at that moment and all of it is kept in
    /// the same step. Kept a widget at a time, a request that read the placements in between
    /// (a watch of the widgets placing one anew does) saw a widget alone in a new stack, made
    /// it a plain widget again as a stack of one, and so took the stack apart.
    fn change_stack(
        &self,
        user: &str,
        android: &U,
        providers: &std::collections::BTreeMap<i32, WidgetProvider>,
        widget_id: i32,
        change: widget_stacks::StackChange,
    ) -> Result<std::collections::BTreeMap<i32, Placement>, widget_stacks::StackRefusal> {
        let mut decided = Ok(std::collections::BTreeMap::new());
        let kept = self.placements.update(user, &mut |all| {
            decided = widget_stacks::arrange(all, providers, widget_id, change);
            match &decided {
                Ok(changes) => made_whole_with(all, changes),
                Err(_) => made_whole(all),
            }
        });
        if let Err(why) = kept {
            eprintln!("widgets: the stack change of widget {widget_id} is not kept: {why}");
        }
        let changes = decided?;
        let ids: Vec<i32> = changes.keys().copied().collect();
        if !ids.is_empty() {
            android.announce_widgets(&ids);
        }
        Ok(changes)
    }

    /// Makes a change to a widget stack: its widgets' placements change, are kept, and every
    /// watch of the widgets hears them.
    fn arrange_widget_stack(
        &self,
        peer: &Peer,
        arrange: types::ArrangeWidgetStack,
    ) -> response::Body {
        use widget_stacks::StackChange;
        let change = match types::WidgetStackChange::try_from(arrange.change) {
            Ok(types::WidgetStackChange::Join) => StackChange::Join {
                onto: arrange.other,
            },
            Ok(types::WidgetStackChange::Show) => StackChange::Show,
            Ok(types::WidgetStackChange::Move) => StackChange::Move {
                to: u32::try_from(arrange.other).unwrap_or(0),
            },
            Ok(types::WidgetStackChange::TakeOut) => StackChange::TakeOut,
            Ok(types::WidgetStackChange::Break) => StackChange::Break,
            Ok(types::WidgetStackChange::Unspecified) | Err(_) => {
                return error(
                    ErrorCode::UnknownRequest,
                    format!("{} is not a change to a widget stack", arrange.change),
                )
            }
        };
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        let providers: std::collections::BTreeMap<i32, WidgetProvider> =
            android.widgets().into_iter().collect();
        match self.change_stack(
            &peer.user,
            android.as_ref(),
            &providers,
            arrange.widget_id,
            change,
        ) {
            Ok(_) => {
                eprintln!(
                    "widgets: {} changes the stack of widget {}: {change:?}",
                    peer.user, arrange.widget_id
                );
                response::Body::Done(types::Done {})
            }
            Err(why) => error(ErrorCode::WidgetRefused, why.to_string()),
        }
    }

    /// Forgets the place of the removed widget `widget_id` and takes it out of its stack, in
    /// one step: the stack shows another, or is a plain widget once one is left. Every watch
    /// hears the widgets that moved.
    fn forget_widget(&self, user: &str, android: &U, widget_id: i32) {
        let mut moved = std::collections::BTreeMap::new();
        let kept = self.placements.update(user, &mut |all| {
            moved = widget_stacks::after_removal(all, widget_id);
            let mut keep = made_whole_with(all, &moved);
            keep.insert(widget_id, None);
            keep
        });
        if let Err(why) = kept {
            eprintln!("widgets: the place of removed widget {widget_id} stays kept: {why}");
        }
        let ids: Vec<i32> = moved.into_keys().collect();
        if !ids.is_empty() {
            android.announce_widgets(&ids);
        }
    }

    fn widget_pointer(&self, peer: &Peer, pointer: types::WidgetPointer) -> response::Body {
        if !pointer.x.is_finite()
            || !pointer.y.is_finite()
            || pointer.x.abs() > widgets::MAX_SIDE as f32 * 2.0
            || pointer.y.abs() > widgets::MAX_SIDE as f32 * 2.0
        {
            return error(
                ErrorCode::UnknownRequest,
                "a widget's pointer position is outside its window".into(),
            );
        }
        let action = match types::PointerAction::try_from(pointer.action) {
            Ok(types::PointerAction::Down) => control::PointerAction::Down,
            Ok(types::PointerAction::Move) => control::PointerAction::Move,
            Ok(types::PointerAction::Up) => control::PointerAction::Up,
            Ok(types::PointerAction::Cancel) => control::PointerAction::Cancel,
            _ => {
                return error(
                    ErrorCode::UnknownRequest,
                    "a widget takes presses, moves, releases and cancels".into(),
                )
            }
        };
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if !android
            .widgets()
            .iter()
            .any(|(id, _)| *id == pointer.widget_id)
        {
            return error(
                ErrorCode::UnknownRequest,
                format!("there is no widget {}", pointer.widget_id),
            );
        }
        match android.widget_pointer(control::WidgetPointer {
            widget_id: pointer.widget_id,
            action: action as i32,
            pointer_id: pointer.pointer_id.min(31),
            x: pointer.x,
            y: pointer.y,
        }) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    /// Answers a WatchAppAudio request with the outputs of the caller's guest's sound now,
    /// then passes every new list until the client goes away. The client sends nothing more:
    /// anything it sends closes the connection, except a frame that cannot be read, which is
    /// dropped.
    fn watch_app_audio(&self, mut connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        let watched = match self.guests.guest(&peer.user) {
            Err(why) => Err(error(ErrorCode::Unavailable, why)),
            Ok(android) => android.watch_app_audio().ok_or_else(|| {
                error(
                    ErrorCode::Unavailable,
                    format!(
                        "this {} says nothing of its apps' sound",
                        U::Subsystem::IDENTITY.guest
                    ),
                )
            }),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(body) => {
                let _ = send(
                    &mut *connection,
                    Body::Response(Response {
                        id,
                        body: Some(body),
                    }),
                );
                return;
            }
        };
        let answer = Response {
            id,
            body: Some(response::Body::AppAudio(app_audio::streams_to_host_api(
                &watch.streams,
            ))),
        };
        if send(&mut *connection, Body::Response(answer)).is_err() {
            return;
        }
        let bell = Bell::new();
        watch.events.ring(&bell);
        let events = watch.events;
        carry_stream::<U::Subsystem>(
            connection,
            peer,
            "watches its apps' sound",
            bell,
            |out| {
                pass_on(&events, |streams| {
                    out.send(Body::AppAudio(app_audio::streams_to_host_api(&streams)))
                })
            },
            |frame, _| nothing_expected(&frame, peer, "watches its apps' sound"),
        );
    }

    /// Answers `request`, or gives it back when it is one only the guest answers.
    fn answer(&self, peer: &Peer, client: &str, request: Request) -> Answer {
        let body = match request.body {
            None => error(
                ErrorCode::UnknownRequest,
                "the request is empty or of a kind this service does not know; \
                 update the service"
                    .into(),
            ),
            Some(request::Body::UpdateProgram(_)) => self.update_program(peer),
            Some(request::Body::GetSettings(_)) => self.get_settings(peer),
            Some(request::Body::ListAppWindowSettings(_)) => self.app_window_settings(peer, None),
            Some(request::Body::SetAppWindowSettings(set)) => {
                self.app_window_settings(peer, Some(set.app.unwrap_or_default()))
            }
            Some(request::Body::SetSettings(set)) => self.set_settings(peer, set),
            Some(request::Body::GetVmId(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => response::Body::VmId(types::VmId {
                    vm_id: android.vm_id().unwrap_or_default(),
                }),
            },
            Some(request::Body::ListTasks(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => response::Body::Tasks(tasks_to_wire(
                    android
                        .watch_tasks()
                        .map(|watch| watch.current)
                        .unwrap_or_default(),
                )),
            },
            Some(request::Body::ListApps(list)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match list.refresh.then(|| android.refresh_apps()) {
                    Some(Err(TaskRequestError::NotRunning(why))) => {
                        error(ErrorCode::NotRunning, why)
                    }
                    Some(Err(TaskRequestError::Failed(why))) => error(ErrorCode::Unavailable, why),
                    Some(Ok(())) | None => {
                        self.keep_apps(&peer.user, android.as_ref());
                        let mut installed = installed_to_wire(
                            android
                                .watch_tasks()
                                .and_then(|watch| installed_of(watch.current)),
                        );
                        self.guest.fill_apps(self, &peer.user, &mut installed);
                        response::Body::InstalledApps(installed)
                    }
                },
            },
            Some(request::Body::OpenAppSettings(open)) => {
                let page = match open.page() {
                    types::AppSettingsPage::Details => AppSettingsPage::Details,
                    types::AppSettingsPage::AspectRatio => AppSettingsPage::AspectRatio,
                    types::AppSettingsPage::OpenByDefault => AppSettingsPage::OpenByDefault,
                    types::AppSettingsPage::Notifications => AppSettingsPage::Notifications,
                };
                self.open_app_settings(peer, &open.package_name, page)
            }
            Some(request::Body::CloseTask(close)) => self.request(
                peer,
                TaskRequest::Close {
                    task_id: close.task_id,
                },
            ),
            Some(request::Body::LaunchApp(launch)) if launch.new_window => self.request(
                peer,
                TaskRequest::NewWindow {
                    package_name: launch.package_name,
                },
            ),
            Some(request::Body::LaunchApp(launch)) => self.request(
                peer,
                TaskRequest::Launch {
                    package_name: launch.package_name,
                },
            ),
            Some(request::Body::StopApp(stop)) => self.request(
                peer,
                TaskRequest::StopApp {
                    package_name: stop.package_name,
                },
            ),
            Some(request::Body::LaunchShortcut(launch)) => self.request(
                peer,
                TaskRequest::LaunchShortcut {
                    package_name: launch.package_name,
                    shortcut_id: launch.shortcut_id,
                },
            ),
            Some(request::Body::AnswerPinShortcut(answer)) => self.request(
                peer,
                TaskRequest::AnswerPinShortcut {
                    request_id: answer.request_id,
                    accepted: answer.accepted,
                },
            ),
            Some(request::Body::ResizeTask(resize)) => {
                let started = Instant::now();
                let answer = self.request(
                    peer,
                    TaskRequest::Resize {
                        task_id: resize.task_id,
                        width: resize.width,
                        height: resize.height,
                        live: resize.live,
                    },
                );
                self.trace_resize(&resize, started);
                answer
            }
            Some(request::Body::SetTaskDensity(density)) => self.request(
                peer,
                TaskRequest::SetDensity {
                    task_id: density.task_id,
                    density_dpi: density.density_dpi,
                    forced: density.forced,
                },
            ),
            Some(request::Body::SetOverlayDensity(density)) => self.request(
                peer,
                TaskRequest::SetOverlayDensity {
                    overlay_id: density.overlay_id,
                    density_dpi: density.density_dpi,
                },
            ),
            // The message stays in the protocol so that its field number is never reused, but
            // the guest no longer takes a monitor for the tasks it starts: a task starts at
            // the guest's own density and size, and its window gives it its monitor's density
            // once it opens.
            Some(request::Body::LaunchPlacement(_)) => error(
                ErrorCode::UnknownRequest,
                format!(
                    "tasks start at {}'s own density; this host takes no launch placement",
                    U::Subsystem::IDENTITY.guest
                ),
            ),
            Some(request::Body::SetCaptionCompat(compat)) => self.request(
                peer,
                TaskRequest::CaptionCompat {
                    below_title_bar: compat.below_title_bar,
                    keep_focus: compat.keep_focus,
                    title_bar_contract: compat.title_bar_contract,
                    desktop_caption: compat.desktop_caption,
                },
            ),
            Some(request::Body::SetCaptionGeometry(geometry)) => self.request(
                peer,
                TaskRequest::CaptionGeometry {
                    bands: geometry
                        .caption
                        .into_iter()
                        .map(|band| dsx_window::tasks::DensityCaption {
                            density_dpi: band.density_dpi,
                            height: band.height,
                            start_width: band.start_width,
                            end_width: band.end_width,
                            app_drawn_height: band.app_drawn_height,
                        })
                        .collect(),
                },
            ),
            Some(request::Body::SetTaskCaption(caption)) => self.request(
                peer,
                TaskRequest::SetCaption {
                    task_id: caption.task_id,
                    height: caption.height,
                    start_width: caption.start_width,
                    end_width: caption.end_width,
                    app_drawn_height: caption.app_drawn_height,
                },
            ),
            Some(request::Body::SetTaskFullScreen(full)) => self.request(
                peer,
                TaskRequest::SetFullScreen {
                    task_id: full.task_id,
                    in_window: full.in_window,
                },
            ),
            Some(request::Body::SetTaskReturnSize(size)) => self.request(
                peer,
                TaskRequest::SetReturnSize {
                    task_id: size.task_id,
                    width: size.width,
                    height: size.height,
                },
            ),
            Some(request::Body::SetTaskTurnSize(size)) => self.request(
                peer,
                TaskRequest::SetTurnSize {
                    task_id: size.task_id,
                    width: size.width,
                    height: size.height,
                },
            ),
            Some(request::Body::RequestTaskFrame(frame)) => self.request(
                peer,
                TaskRequest::RequestFrame {
                    task_id: frame.task_id,
                },
            ),
            Some(request::Body::SetWindowsShown(shown)) => {
                self.request(peer, TaskRequest::WindowsShown { shown: shown.shown })
            }
            Some(request::Body::SetTasksShown(shown)) => self.request(
                peer,
                TaskRequest::TasksShown {
                    task_ids: shown.task_ids,
                },
            ),
            Some(request::Body::SetGraphicsWaits(waits)) => self.request(
                peer,
                TaskRequest::GraphicsWaits {
                    process_ids: waits.process_ids,
                },
            ),
            Some(request::Body::SetDisplayVsync(vsync)) => self.request(
                peer,
                TaskRequest::DisplayVsync {
                    since_vblank: std::time::Duration::from_nanos(
                        vsync.since_vblank_ns.max(0) as u64
                    ),
                    period: (vsync.period_ns > 0)
                        .then(|| std::time::Duration::from_nanos(vsync.period_ns as u64)),
                },
            ),
            Some(request::Body::ReportTouchGestures(report)) => {
                self.report_touch_gestures(peer, report)
            }
            Some(request::Body::ReportGraphics(report)) => self.report_graphics(peer, report),
            Some(request::Body::IsKernelProcess(asked)) => {
                let folders = self.held_folders(&peer.user);
                response::Body::KernelProcess(types::KernelProcess {
                    is_kernel: folders.is_some_and(|it| it.is_kernel(asked.process_id)),
                })
            }
            // The renderer has every piece from the guest's kernel, on a link of its own: the
            // service backs none, and has none to drop.
            Some(request::Body::GrowGraphicsMemory(_) | request::Body::GrowGraphicsTable(_)) => {
                response::Body::GraphicsMemoryGrowth(types::GraphicsMemoryGrowth {
                    piece: None,
                    refused: types::GraphicsMemoryRefusal::NoWindow as i32,
                    detail: "the guest's kernel lends its graphics memory to the renderer; the \
                             service has none to give"
                        .into(),
                })
            }
            Some(
                request::Body::ShrinkGraphicsMemory(_) | request::Body::ShrinkGraphicsTable(_),
            ) => response::Body::Done(types::Done {}),
            Some(request::Body::ListGraphicsMemory(_)) => self.list_graphics_memory(peer),
            // The memory of a document goes back with the last reference to it, which the
            // service has no part in.
            Some(request::Body::ReleasePrintJobDocument(_)) => response::Body::Done(types::Done {}),
            Some(request::Body::ReportDevicePort(report)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    android.device_port_listening(report.port);
                    response::Body::Done(types::Done {})
                }
            },
            // A guest with nothing to draw on would boot to empty windows and say nothing
            // of why; the caller learns what to install instead.
            Some(request::Body::StartSession(_))
                if self
                    .graphics_of(&peer.user)
                    .refuses_start(U::Subsystem::IDENTITY.guest)
                    .is_some() =>
            {
                let why = self
                    .graphics_of(&peer.user)
                    .refuses_start(U::Subsystem::IDENTITY.guest)
                    .unwrap_or_default();
                eprintln!(
                    "local API: not starting the {} of {}: {why}",
                    U::Subsystem::IDENTITY.guest,
                    peer.user
                );
                error(ErrorCode::Unavailable, why)
            }
            Some(request::Body::ReportPrintJob(report)) => self.report_print_job(peer, report),
            Some(request::Body::LayOutPrintJob(layout)) => self.lay_out_print_job(peer, layout),
            Some(request::Body::ReportGeocode(report)) => self.report_geocode(peer, report),
            Some(request::Body::ListWidgetProviders(list)) => self.widget_providers(peer, list),
            Some(request::Body::GetWidgetPreviews(get)) => self.widget_previews(peer, get),
            Some(request::Body::DragOut(out)) => self.drag_out(peer, out),
            Some(request::Body::ReadDrag(read)) => self.read_drag(peer, read),
            Some(request::Body::EndDrag(end)) => self.end_drag(peer, end),
            Some(request::Body::AddWidget(add)) => self.add_widget(peer, add),
            Some(request::Body::RemoveWidget(remove)) => self.remove_widget(peer, remove.widget_id),
            Some(request::Body::ReconfigureWidget(reconfigure)) => {
                self.reconfigure_widget(peer, reconfigure.widget_id)
            }
            Some(request::Body::ListWidgets(_)) => self.list_widgets(peer),
            Some(request::Body::PlaceWidget(place)) => self.place_widget(peer, place),
            Some(request::Body::ArrangeWidgetStack(arrange)) => {
                self.arrange_widget_stack(peer, arrange)
            }
            Some(request::Body::WidgetPointer(pointer)) => self.widget_pointer(peer, pointer),
            Some(request::Body::FreezeSession(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => match android.freeze() {
                    Ok(()) => status(android.as_ref()),
                    Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
                    Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
                },
            },
            Some(request::Body::GetStatus(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => status(android.as_ref()),
            },
            Some(request::Body::StartSession(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    android
                        .start_because(&format!("{client} of {} through the local API", peer.user));
                    status(android.as_ref())
                }
            },
            Some(request::Body::StopSession(_)) => match self.guests.guest(&peer.user) {
                Err(why) => error(ErrorCode::Unavailable, why),
                Ok(android) => {
                    android.stop();
                    status(android.as_ref())
                }
            },
            Some(body) => {
                return Answer::Guests(Request {
                    id: request.id,
                    body: Some(body),
                })
            }
        };
        Answer::Answered(Response {
            id: request.id,
            body: Some(body),
        })
    }
}

/// What the service makes of a request it reads.
///
/// Each value is moved once, from the answer to the send, and never kept, so the request is not
/// boxed: a box would cost an allocation on every request the guest's part answers.
#[allow(clippy::large_enum_variant)]
enum Answer {
    /// Its answer.
    Answered(Response),
    /// The request itself, which only the guest's part answers ([`GuestApi::serve_request`]).
    Guests(Request),
}

impl<U: ?Sized + UserGuest + 'static> ApiService<U> {
    /// Logs that the resize went to the guest: each size when detail is on, and otherwise the
    /// end of a drag, at most a few times a second.
    fn trace_resize(&self, resize: &types::ResizeTask, started: Instant) {
        let now = Instant::now();
        let size = (resize.width, resize.height);
        let mut detail = format!(
            "live={} took={}",
            resize.live,
            resize_trace::millis(now.saturating_duration_since(started))
        );
        let wall = resize_trace::wall_now();
        let mut trace = self.resize_trace.lock().unwrap_or_else(|e| e.into_inner());
        if resize.live {
            trace.live_sent(resize.task_id, size, now);
        } else if let Some(since) = trace.since_live(resize.task_id, size, now) {
            detail.push_str(&format!(" since_live={}", resize_trace::millis(since)));
        }
        let line = if trace.detailed() {
            trace.stage(
                resize.task_id,
                "service.forwarded",
                size,
                &detail,
                now,
                wall,
            )
        } else if !resize.live {
            trace.summary(
                resize.task_id,
                "service.forwarded",
                size,
                &detail,
                now,
                wall,
            )
        } else {
            None
        };
        if let Some(line) = line {
            eprintln!("local API: {line}");
        }
    }

    fn request(&self, peer: &Peer, request: TaskRequest) -> response::Body {
        let android = match self.guests.guest(&peer.user) {
            Ok(android) => android,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        match android.request(request) {
            Ok(()) => response::Body::Done(types::Done {}),
            Err(TaskRequestError::NotRunning(why)) => error(ErrorCode::NotRunning, why),
            Err(TaskRequestError::Failed(why)) => error(ErrorCode::Unavailable, why),
        }
    }

    fn update_program(&self, peer: &Peer) -> response::Body {
        let Some(program) = &self.program else {
            return error(
                ErrorCode::UpdateFailed,
                format!(
                    "this service does not update {}; install the new version by hand",
                    U::Subsystem::IDENTITY.short
                ),
            );
        };
        eprintln!(
            "local API: {} asked to update {} now",
            peer.user,
            U::Subsystem::IDENTITY.short
        );
        match program.update_now() {
            Ok(update) => response::Body::ProgramUpdate(types::ProgramUpdate {
                installing: update.installing.unwrap_or_default(),
                detail: update.detail,
            }),
            Err(why) => error(ErrorCode::UpdateFailed, why),
        }
    }
}

impl<U: ?Sized + UserGuest + 'static> ApiService<U> {
    /// Answers with the caller's window settings for every app, after replacing one app's
    /// when `set` carries them.
    fn app_window_settings(
        &self,
        peer: &Peer,
        set: Option<types::AppWindowSettings>,
    ) -> response::Body {
        let Some((store, _)) = &self.settings else {
            return Self::no_settings();
        };
        let mut apps = match store.app_windows(&peer.user) {
            Ok(apps) => apps,
            Err(why) => return error(ErrorCode::Unavailable, why),
        };
        if let Some(set) = set {
            let checked = AppWindowSettings::from_wire(&U::Subsystem::GUEST_MODEL, &set)
                .checked(&U::Subsystem::GUEST_MODEL)
                .and_then(|app| app_windows::replace(&apps, app));
            let replaced = match checked {
                Ok(replaced) => replaced,
                Err(why) => return error(ErrorCode::InvalidSetting, why),
            };
            if let Err(why) = store.set_app_windows(&peer.user, &replaced) {
                return error(ErrorCode::Unavailable, why);
            }
            self.settings_saves.saved();
            eprintln!(
                "local API: {} changed the window settings of {}",
                peer.user, set.package_name
            );
            apps = replaced;
        }
        // Every app without its own choice follows the user's, so a window manager reads both
        // in one answer.
        let defaults = store
            .get(&peer.user)
            .map(|settings| settings.app_full_screen)
            .unwrap_or_default();
        response::Body::AppWindowSettings(types::AppWindowSettingsList {
            apps: apps
                .iter()
                .map(|app| app.to_wire(&U::Subsystem::GUEST_MODEL))
                .collect(),
            defaults: Some(defaults.to_wire()),
        })
    }

    pub fn no_settings() -> response::Body {
        error(
            ErrorCode::Unavailable,
            "this service keeps no settings; update the service".into(),
        )
    }

    fn get_settings(&self, peer: &Peer) -> response::Body {
        let Some((store, facts)) = &self.settings else {
            return Self::no_settings();
        };
        match store.get(&peer.user) {
            Ok(settings) => {
                let mut wire = settings_to_wire(
                    &settings,
                    &self.facts_now(facts),
                    self.guest.settings_wire(),
                );
                wire.network = self.network_now(&peer.user);
                wire.shared_folder_states = states_to_wire(&self.folder_states(&peer.user));
                self.guest
                    .settings_into(self, &peer.user, &settings, store.as_ref(), &mut wire);
                self.touch_gestures_now(&peer.user, &mut wire);
                self.graphics_now(&peer.user, &mut wire);
                wire.imported_certificates = self.host_certificates_now(&peer.user);
                response::Body::Settings(wire)
            }
            Err(why) => error(ErrorCode::Unavailable, why),
        }
    }

    /// What the caller's window manager last said its graphics renderer runs on, into `wire`.
    fn graphics_now(&self, user: &str, wire: &mut types::Settings) {
        let state = self.graphics_of(user);
        wire.graphics_state = state.as_str().to_string();
        wire.graphics_detail = state.detail().to_string();
    }

    /// What the window manager of `user` last said its graphics renderer runs on.
    fn graphics_of(&self, user: &str) -> GraphicsState {
        self.graphics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(user)
            .cloned()
            .unwrap_or_default()
    }

    /// The cap the settings put on the graphics memory of the caller's guest, which its renderer
    /// keeps to; 0 for none.
    fn list_graphics_memory(&self, peer: &Peer) -> response::Body {
        let window = self
            .guests
            .guest(&peer.user)
            .ok()
            .and_then(|android| android.graphics_window());
        response::Body::GraphicsMemoryPieces(types::GraphicsMemoryPieces {
            cap: window.and_then(|window| window.cap_bytes).unwrap_or(0),
            ..types::GraphicsMemoryPieces::default()
        })
    }

    /// Keeps what the caller's window manager says its graphics renderer runs on: for the
    /// settings it reports next, and to keep a guest with nothing to draw on from starting.
    fn report_graphics(&self, peer: &Peer, report: types::ReportGraphics) -> response::Body {
        let state = GraphicsState::from_wire(&report.state, &report.detail);
        let mut reports = self.graphics.lock().unwrap_or_else(|e| e.into_inner());
        if reports.get(&peer.user) != Some(&state) {
            eprintln!(
                "local API: the graphics renderer of {} runs on {}: {}",
                peer.user,
                match &state {
                    GraphicsState::Unknown => "something it does not say",
                    GraphicsState::Native(_) => "a native Vulkan driver",
                    GraphicsState::Layered(_) => "Dozen (Vulkan on Direct3D 12)",
                    GraphicsState::LayeredOnCpu(_) =>
                        "Dozen on the software Direct3D 12 device (the CPU draws)",
                    GraphicsState::Unavailable(_) => "nothing: it found no Vulkan it can use",
                },
                state.detail()
            );
        }
        reports.insert(peer.user.clone(), state);
        response::Body::Done(types::Done {})
    }

    /// The root certificates added to the computer that the caller's guest is given, as its
    /// session last read them; none when it has no guest.
    fn host_certificates_now(&self, user: &str) -> Vec<types::ImportedCertificate> {
        self.guests
            .guest(user)
            .map(|android| android.host_certificates())
            .unwrap_or_default()
            .into_iter()
            .map(|certificate| types::ImportedCertificate {
                subject: certificate.subject,
                issuer: certificate.issuer,
                source: certificate.source,
                location: certificate.location,
                sha256: certificate.sha256,
                not_after: certificate.not_after,
            })
            .collect()
    }

    /// What the caller's window manager last said about the host's touch gestures, into
    /// `wire`.
    fn touch_gestures_now(&self, user: &str, wire: &mut types::Settings) {
        let reports = self
            .touch_gestures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let state = reports.get(user).cloned().unwrap_or_default();
        wire.touch_gestures_state = state.as_str().to_string();
        wire.touch_gestures_problem = state.problem().to_string();
    }

    /// Keeps what the caller's window manager says about the host's touch gestures, for the
    /// settings it reports next.
    fn report_touch_gestures(
        &self,
        peer: &Peer,
        report: types::ReportTouchGestures,
    ) -> response::Body {
        let state = TouchGesturesState::from_wire(&report.state, &report.problem);
        let mut reports = self
            .touch_gestures
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if reports.get(&peer.user) != Some(&state) {
            match &state {
                TouchGesturesState::Failed(problem) => eprintln!(
                    "local API: the window manager of {} cannot turn the host's touch gestures \
                     off: {problem}",
                    peer.user
                ),
                other => eprintln!(
                    "local API: the window manager of {} says the host's touch gestures are {}",
                    peer.user,
                    if other.as_str().is_empty() {
                        "unknown"
                    } else {
                        other.as_str()
                    }
                ),
            }
        }
        reports.insert(peer.user.clone(), state);
        response::Body::Done(types::Done {})
    }

    /// The folders a program of `user`'s holds for their guest, if one is to.
    fn held_folders(&self, user: &str) -> Option<Arc<HeldFolders>> {
        self.guests.guest(user).ok()?.held_folders()
    }

    /// What became of each folder `user` shares, where a program of theirs holds them.
    fn folder_states(&self, user: &str) -> FolderStates {
        let held = self.held_folders(user);
        held.map(|folders| folders.states()).unwrap_or_default()
    }

    /// The caller's network, as their guest reports it.
    fn network_now(&self, user: &str) -> Option<types::NetworkStatus> {
        let network = self.guests.guest(user).ok()?.network()?;
        Some(network.to_wire())
    }

    fn set_settings(&self, peer: &Peer, set: types::SetSettings) -> response::Body {
        let Some((store, facts)) = &self.settings else {
            return Self::no_settings();
        };
        let Some(wanted) = set.settings else {
            return error(
                ErrorCode::InvalidSetting,
                "the request carries no settings".into(),
            );
        };
        // The guest's own settings come as its part reads them, unless it refuses them.
        let guest_wire = self.guest.settings_wire();
        if let Some(why) = guest_wire.refusal(&wanted) {
            return error(ErrorCode::InvalidSetting, why);
        }
        let guest = guest_wire.read(&wanted);
        let wanted = Settings {
            render_gpu: wanted.render_gpu,
            freeze: wanted.freeze,
            clipboard: wanted.clipboard,
            stop_without_asking: wanted.stop_without_asking,
            memory_limit_mb: wanted.memory_limit_mb,
            program_updates: wanted.program_updates,
            prerelease_updates: wanted.prerelease_updates,
            image_updates: wanted.image_updates,
            input_trace: wanted.input_trace,
            resize_trace: wanted.resize_trace,
            file_sharing: wanted.file_sharing,
            shared_folders: wanted.shared_folders,
            touch_gestures_off: wanted.touch_gestures_off,
            image_auto_restart: wanted.image_auto_restart,
            start_at_sign_in: wanted.start_at_sign_in,
            host_certificates: wanted.host_certificates,
            app_full_screen: app_full_screen_from_wire(
                wanted.app_fullscreen,
                wanted.app_immersive,
                wanted.app_top_edge_reveal,
            ),
            // A client older than the setting sends none, which keeps what the user chose.
            vulkan_driver: if wanted.vulkan_driver.trim().is_empty() {
                store
                    .get(&peer.user)
                    .map(|current| current.vulkan_driver)
                    .unwrap_or_else(|_| crate::settings::VULKAN_DRIVERS[0].to_string())
            } else {
                wanted.vulkan_driver
            },
            guest,
        };
        // What the organization's policy decides is not the caller's to change, whoever asks.
        if let Some(why) = crate::org_policy::settings_refusal(&self.org_policy_now(), &wanted) {
            return error(ErrorCode::NotAllowed, why);
        }
        // The update and trace settings apply to every user of the machine, so only an
        // administrator may change them; the caller's own settings are theirs to change.
        let machine = store.machine();
        let mut changed: Vec<String> = [
            (
                "program updates",
                wanted.program_updates != machine.program_updates,
            ),
            (
                "pre-release updates",
                wanted.prerelease_updates != machine.prerelease_updates,
            ),
            (
                "image updates",
                wanted.image_updates != machine.image_updates,
            ),
            ("input trace", wanted.input_trace != machine.input_trace),
            ("resize trace", wanted.resize_trace != machine.resize_trace),
        ]
        .into_iter()
        .filter(|(_, changed)| *changed)
        .map(|(name, _)| name.to_string())
        .collect();
        // And the guest's own settings of the machine, by their names in the file.
        changed.extend(
            wanted
                .guest
                .machine
                .changed(&machine.guest)
                .into_iter()
                .map(|name| name.replace('_', " ")),
        );
        if !changed.is_empty() && !peer.administrator {
            return error(
                ErrorCode::NotAllowed,
                format!(
                    "only an administrator can change this setting ({}); it applies to every \
                     user of this computer. Run the command as an administrator.",
                    changed.join(", ")
                ),
            );
        }
        match store.set(&peer.user, &wanted) {
            Ok(settings) => {
                // Saved, whatever follows: the window managers read them again.
                self.settings_saves.saved();
                // The caller's guest follows the freeze, clipboard, file sharing, restart and
                // certificate settings at once.
                if let Ok(android) = self.guests.guest(&peer.user) {
                    android.freeze_when_idle(settings.freeze);
                    android.share_clipboard(settings.clipboard);
                    android.share_folders(settings.file_sharing, settings.shared_folders.clone());
                    android.image_auto_restart(settings.image_auto_restart);
                    android.trust_host_certificates(settings.host_certificates);
                    // And the guest's own settings; what it cannot follow now stays as chosen,
                    // but the caller learns why.
                    if let Err(why) = self.guest.apply_settings(
                        self,
                        &peer.user,
                        android.as_ref(),
                        store.as_ref(),
                        &settings,
                    ) {
                        return error(ErrorCode::InvalidSetting, why);
                    }
                }
                if settings.resize_trace != machine.resize_trace {
                    *self.resize_trace.lock().unwrap_or_else(|e| e.into_inner()) =
                        ResizeTrace::new(settings.resize_trace, Instant::now());
                }
                // One line says what each setting now is, the guest's own among the others.
                let mut said: Vec<(&str, String)> = vec![
                    ("render_gpu", format!("render GPU {}", settings.render_gpu)),
                    (
                        "vulkan_driver",
                        format!("Vulkan driver {}", settings.vulkan_driver),
                    ),
                    ("freeze", format!("freeze {}", on_off(settings.freeze))),
                    (
                        "clipboard",
                        format!("clipboard {}", on_off(settings.clipboard)),
                    ),
                    (
                        "program_updates",
                        format!(
                            "program updates {} ({} channel)",
                            on_off(settings.program_updates),
                            crate::update::program::ReleaseChannel::from_prereleases(
                                settings.prerelease_updates
                            )
                        ),
                    ),
                    (
                        "image_updates",
                        format!("image updates {}", on_off(settings.image_updates)),
                    ),
                    (
                        "input_trace",
                        format!("input trace {}", on_off(settings.input_trace)),
                    ),
                    (
                        "resize_trace",
                        format!("resize trace {}", on_off(settings.resize_trace)),
                    ),
                    (
                        "file_sharing",
                        format!(
                            "file sharing {} ({})",
                            on_off(settings.file_sharing),
                            settings.shared_folders.join(", ")
                        ),
                    ),
                    (
                        "touch_gestures_off",
                        format!(
                            "touch gestures off in task windows {}",
                            on_off(settings.touch_gestures_off)
                        ),
                    ),
                    (
                        "image_auto_restart",
                        format!("image auto-restart {}", on_off(settings.image_auto_restart)),
                    ),
                    (
                        "host_certificates",
                        format!("host certificates {}", on_off(settings.host_certificates)),
                    ),
                    (
                        "app_full_screen",
                        format!(
                            "app full screen on the {} (bars hidden alone: on the {}), full \
                             screen title bar at the top edge {}",
                            settings.app_full_screen.fullscreen.name(),
                            settings.app_full_screen.immersive.name(),
                            on_off(settings.app_full_screen.top_edge_reveal)
                        ),
                    ),
                ];
                for (after, part) in self.guest.settings_said(&settings) {
                    // After the setting it follows, and after what the guest said there before.
                    let at = said
                        .iter()
                        .rposition(|(name, _)| *name == after)
                        .map_or(said.len(), |at| at + 1);
                    said.insert(at, (after, part));
                }
                eprintln!(
                    "local API: {} changed the settings: {}",
                    peer.user,
                    said.into_iter()
                        .map(|(_, part)| part)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                // What the guest does at once for a change of the computer's settings.
                self.guest.machine_settings_changed(
                    self,
                    &peer.user,
                    store.as_ref(),
                    &machine,
                    &settings,
                );
                let mut wire = settings_to_wire(
                    &settings,
                    &self.facts_now(facts),
                    self.guest.settings_wire(),
                );
                wire.network = self.network_now(&peer.user);
                wire.shared_folder_states = states_to_wire(&self.folder_states(&peer.user));
                self.guest
                    .settings_into(self, &peer.user, &settings, store.as_ref(), &mut wire);
                self.touch_gestures_now(&peer.user, &mut wire);
                self.graphics_now(&peer.user, &mut wire);
                wire.imported_certificates = self.host_certificates_now(&peer.user);
                response::Body::Settings(wire)
            }
            Err(why) => error(ErrorCode::InvalidSetting, why),
        }
    }
}

pub fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

pub fn not_a_package(package: &str) -> response::Body {
    error(
        ErrorCode::UnknownRequest,
        format!(
            "{:?} is not a package name, such as com.example.notes",
            package.chars().take(80).collect::<String>()
        ),
    )
}

fn status<U: ?Sized + UserGuest>(android: &U) -> response::Body {
    response::Body::Status(types::Status {
        state: crate::status::state_to_wire(android.state()) as i32,
        last_reason: android.last_reason().unwrap_or_default(),
        update_notice: android.update_notice().unwrap_or_default(),
        problem: android.problem().unwrap_or_default(),
        program_update: android.program_update().map(|progress| progress.to_wire()),
    })
}

/// The status of `android` as a watch of the status tells it.
fn status_now<U: ?Sized + UserGuest>(android: &U) -> crate::status::StatusNow<U::Subsystem> {
    crate::status::StatusNow {
        state: android.state(),
        last_reason: android.last_reason(),
        vm_id: android.vm_id(),
        update_notice: android.update_notice(),
        problem: android.problem(),
        program_update: android.program_update(),
    }
}

pub fn provider_to_wire(provider: &WidgetProvider) -> types::WidgetProvider {
    types::WidgetProvider {
        provider: provider.provider.clone(),
        package_name: provider.package_name.clone(),
        label: provider.label.clone(),
        preview_png: provider.preview_png.clone(),
        min_width_dp: provider.min_width_dp,
        min_height_dp: provider.min_height_dp,
        default_width_dp: provider.default_width_dp,
        default_height_dp: provider.default_height_dp,
        max_width_dp: provider.max_width_dp,
        max_height_dp: provider.max_height_dp,
        resize_mode: provider.resize_mode,
        needs_configuration: provider.needs_configuration,
        app_label: provider.app_label.clone(),
        reconfigurable: provider.reconfigurable,
    }
}

pub fn provider_from_wire(provider: types::WidgetProvider) -> WidgetProvider {
    WidgetProvider {
        provider: provider.provider,
        package_name: provider.package_name,
        label: provider.label,
        preview_png: provider.preview_png,
        min_width_dp: provider.min_width_dp,
        min_height_dp: provider.min_height_dp,
        default_width_dp: provider.default_width_dp,
        default_height_dp: provider.default_height_dp,
        max_width_dp: provider.max_width_dp,
        max_height_dp: provider.max_height_dp,
        resize_mode: provider.resize_mode,
        needs_configuration: provider.needs_configuration,
        app_label: provider.app_label,
        reconfigurable: provider.reconfigurable,
    }
}

pub fn app_icon_to_wire(icon: &AppIcon) -> types::WidgetAppIcon {
    types::WidgetAppIcon {
        package_name: icon.package_name.clone(),
        icon_png: icon.png.clone(),
    }
}

pub fn app_icon_from_wire(icon: types::WidgetAppIcon) -> AppIcon {
    AppIcon {
        package_name: icon.package_name,
        png: icon.icon_png,
    }
}

pub fn preview_to_wire(preview: &WidgetPreview) -> types::WidgetPreview {
    types::WidgetPreview {
        provider: preview.provider.clone(),
        preview_png: preview.png.clone(),
        source: preview.source.to_wire(),
    }
}

pub fn preview_from_wire(preview: types::WidgetPreview) -> WidgetPreview {
    WidgetPreview {
        provider: preview.provider,
        png: preview.preview_png,
        source: PreviewSource::from_wire(preview.source),
    }
}

pub fn placement_to_wire(placement: Placement) -> types::WidgetPlacement {
    let slot = placement.stack.unwrap_or_default();
    types::WidgetPlacement {
        x: placement.x,
        y: placement.y,
        width_dp: placement.width_dp,
        height_dp: placement.height_dp,
        stack: slot.id,
        stack_order: slot.order,
        stack_shown: slot.shown,
    }
}

/// The stack a placement from the wire names: none for stack 0.
pub fn stack_from_wire(placement: &types::WidgetPlacement) -> Option<widget_stacks::StackSlot> {
    (placement.stack > 0).then_some(widget_stacks::StackSlot {
        id: placement.stack,
        order: placement.stack_order,
        shown: placement.stack_shown,
    })
}

/// The changes that make the placements `all` consistent ([`widget_stacks::normalized`]).
pub fn made_whole(all: &std::collections::BTreeMap<i32, Placement>) -> widgets::PlacementChanges {
    widget_stacks::normalized(all)
        .into_iter()
        .filter(|(widget_id, placement)| all.get(widget_id) != Some(placement))
        .map(|(widget_id, placement)| (widget_id, Some(placement)))
        .collect()
}

/// [`made_whole`] with `changes` made after it: the changes a request keeps in one step with
/// the placements it decided them from.
pub fn made_whole_with(
    all: &std::collections::BTreeMap<i32, Placement>,
    changes: &std::collections::BTreeMap<i32, Placement>,
) -> widgets::PlacementChanges {
    let mut keep = made_whole(all);
    keep.extend(changes.iter().map(|(widget_id, p)| (*widget_id, Some(*p))));
    keep
}

pub fn widget_to_wire(widget: Widget) -> types::Widget {
    types::Widget {
        widget_id: widget.widget_id,
        provider: Some(provider_to_wire(&widget.provider)),
        placement: Some(placement_to_wire(widget.placement)),
    }
}

pub fn widget_from_wire(widget: types::Widget) -> Widget {
    let placement = widget.placement.unwrap_or_default();
    Widget {
        widget_id: widget.widget_id,
        provider: widget.provider.map(provider_from_wire).unwrap_or_default(),
        placement: Placement {
            x: placement.x,
            y: placement.y,
            width_dp: placement.width_dp,
            height_dp: placement.height_dp,
            resized: false,
            stack: stack_from_wire(&placement),
        },
    }
}

pub fn frame_to_wire(frame: WidgetFrame) -> Body {
    Body::WidgetEvent(types::WidgetEvent {
        body: Some(types::widget_event::Body::Frame(types::WidgetFrame {
            widget_id: frame.widget_id,
            width: frame.width,
            height: frame.height,
            png: frame.png,
        })),
    })
}

/// A print layout from the wire.
pub fn layout_from_wire(layout: types::LayOutPrintJob) -> PrintLayout {
    PrintLayout {
        media_width_mils: layout.media_width_mils,
        media_height_mils: layout.media_height_mils,
        landscape: layout.landscape,
        color: layout.color,
        duplex: Duplex::from_wire(layout.duplex),
        dpi: layout.dpi,
        preview: layout.preview,
        pages: ranges_from_wire(&layout.pages),
    }
}

/// Sends a document on a connection that watches print jobs: its header, then its pieces, or
/// only its header when it lies in the memory the guest shares for print documents, where the
/// client reads it.
pub fn send_print_document(out: &Outbox, document: &PrintDocument) -> bool {
    let (in_region, region_id, region_offset) = match &document.pdf {
        PrintPdf::InRegion {
            region_id, offset, ..
        } => (true, *region_id, *offset),
        _ => (false, 0, 0),
    };
    let header = types::PrintJobDocument {
        job_id: document.job_id,
        layout_id: document.layout_id,
        size: document.pdf.size(),
        page_count: document.page_count,
        written: ranges_to_wire(&document.written),
        in_region,
        region_id,
        region_offset,
    };
    if !out.send(Body::PrintJobDocument(header)) {
        return false;
    }
    if in_region {
        return true;
    }
    let mut offset = 0usize;
    for piece in document.pdf.chunks(print::PIECE_BYTES) {
        let data = Body::PrintJobData(types::PrintJobData {
            job_id: document.job_id,
            offset: offset as u64,
            data: piece.to_vec(),
            layout_id: document.layout_id,
        });
        if !out.send(data) {
            return false;
        }
        offset += piece.len();
    }
    true
}
