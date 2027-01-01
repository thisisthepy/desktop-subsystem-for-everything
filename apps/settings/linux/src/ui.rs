//! The window: a list of the installed systems and of what can be installed, and for each system its
//! settings, with their pages in a sidebar as GNOME Settings has them. libadwaita gives it the system's light
//! or dark style and its accent colour.

mod guide;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use crate::guide::Guide;
use crate::install::Installation;
use crate::report::{
    kernel_of, AttachedDisk, Desktop, Feature, Features, Instance, Memory, Offered, Page, Port,
    Report, Setting, Usage,
};
use crate::subsystem::{Following, KernelKind, Program, KERNELS, KINDS, RELEASES};
use crate::texts::{markup, resolve, Texts};
use crate::update::Update;

thread_local! {
    /// The one window, for what the programs say on threads of their own.
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
}

/// Runs the app until its window closes.
pub fn run() -> glib::ExitCode {
    let mut arguments = std::env::args().skip(1);
    // `dsl --state <folder> settings` opens the app on that state.
    let state = arguments
        .find(|word| word == "--state")
        .and_then(|_| arguments.next());
    // The app that runs already comes to the front, unless it shows another state.
    let flags = if state.is_some() {
        gio::ApplicationFlags::NON_UNIQUE
    } else {
        gio::ApplicationFlags::empty()
    };
    let app = adw::Application::builder()
        .application_id(crate::APP_ID)
        .flags(flags)
        .build();
    app.connect_activate(move |app| match app.active_window() {
        Some(window) => window.present(),
        None => build(app, state.clone()),
    });
    // GTK does not see the arguments; they were read above.
    app.run_with_args::<&str>(&[])
}

/// One subsystem: its program, and what that said last.
struct Source {
    program: Program,
    following: Option<Following>,
    /// Which following it is: a line of one that was let go of is not listened to.
    round: u64,
    report: Option<Report>,
    missing: Option<String>,
    update: Update,
}

/// A system by its kind's place in [`KINDS`] and its id.
type Key = (usize, String);

struct App {
    window: adw::ApplicationWindow,
    texts: Texts,
    toasts: adw::ToastOverlay,
    navigation: adw::NavigationView,
    banner: adw::Banner,
    empty: adw::ActionRow,
    list: adw::PreferencesGroup,
    entries: RefCell<Vec<(Key, Entry)>>,
    open: RefCell<Option<System>>,
    sources: RefCell<Vec<Source>>,
    updates: Vec<UpdateRow>,
    /// Installs another system of DSL.
    install: gtk::Button,
    kernels: Vec<KernelRow>,
    /// The systems that are being installed, or were not, and the row of each.
    coming: RefCell<Vec<(usize, Installation, Rc<ComingRow>)>>,
    /// The systems for which something is done meanwhile that nothing else can be asked: they are started or
    /// shut down, removed, moved, or written to a file.
    busy: RefCell<BTreeSet<Key>>,
    removed: RefCell<BTreeSet<Key>>,
    /// The first settings that are open.
    guide: RefCell<Option<Rc<guide::GuideWindow>>>,
    /// DSX's own were open since the app started.
    guided: Cell<bool>,
}

/// The version of a subsystem, and the button that updates it.
struct UpdateRow {
    row: adw::ActionRow,
    button: gtk::Button,
}

/// A system in the list.
struct Entry {
    row: adw::ActionRow,
    state: gtk::Label,
    remove: gtk::Button,
}

/// A kind that is no more than its kernel yet.
struct KernelRow {
    kind: &'static KernelKind,
    row: adw::ActionRow,
    button: gtk::Button,
}

fn build(app: &adw::Application, state: Option<String>) {
    let locales = glib::language_names();
    let texts = Texts::new(resolve(locales.iter().map(|name| name.as_str())));
    let title = texts.get("App_Title");
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(&title)
        .icon_name(crate::APP_ID)
        .default_width(1040)
        .default_height(760)
        .width_request(360)
        .height_request(360)
        .build();
    let folder = std::env::current_exe()
        .ok()
        .and_then(|own| Some(own.parent()?.to_owned()))
        .unwrap_or_else(|| PathBuf::from("."));
    let sources = KINDS
        .iter()
        .map(|kind| Source {
            program: Program::new(&folder, kind, state.clone()),
            following: None,
            round: 0,
            report: None,
            missing: None,
            update: Update::default(),
        })
        .collect();

    let list = adw::PreferencesGroup::new();
    let empty = adw::ActionRow::builder()
        .title(markup(&texts.get("List_Empty")))
        .visible(false)
        .build();
    list.add(&empty);
    let page = adw::PreferencesPage::new();
    page.add(&list);
    let new = adw::PreferencesGroup::builder()
        .title(markup(&texts.get("List_Install")))
        .build();
    let label = texts.get("Install");
    let install = text_button(&label);
    name(&install, &texts.fill("Item_Name", &[&label, "DSL"]));
    install.connect_clicked(|_| with(|own| own.show_guide(own.new_system(None))));
    let dsl = adw::ActionRow::builder()
        .title("DSL")
        .subtitle(markup(&texts.get("About_dsl")))
        .build();
    dsl.add_suffix(&install);
    new.add(&dsl);
    let kernels: Vec<_> = KERNELS.iter().map(kernel_row).collect();
    for kernel in &kernels {
        new.add(&kernel.row);
    }
    let again = link_row(&texts, "Guide_Again", "Guide_AgainDsx");
    again.connect_activated(|_| with(|own| own.show_guide(Some(own.guide_again()))));
    new.add(&again);
    page.add(&new);
    let versions = adw::PreferencesGroup::builder()
        .title(markup(&texts.get("Page_Updates")))
        .build();
    let updates: Vec<_> = (0..KINDS.len()).map(update_row).collect();
    for update in &updates {
        versions.add(&update.row);
    }
    page.add(&versions);
    let banner = adw::Banner::new("");
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.add_top_bar(&banner);
    view.set_content(Some(&page));
    let navigation = adw::NavigationView::new();
    navigation.add(&adw::NavigationPage::new(&view, &texts.get("List_Title")));
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&navigation));
    window.set_content(Some(&toasts));

    let own = Rc::new(App {
        window: window.clone(),
        texts,
        toasts,
        navigation,
        banner,
        empty,
        list,
        entries: RefCell::default(),
        open: RefCell::default(),
        sources: RefCell::new(sources),
        updates,
        install,
        kernels,
        coming: RefCell::default(),
        busy: RefCell::default(),
        removed: RefCell::default(),
        guide: RefCell::default(),
        guided: Cell::new(false),
    });
    APP.set(Some(own.clone()));
    let weak = Rc::downgrade(&own);
    own.navigation.connect_popped(move |_, popped| {
        if let Some(own) = weak.upgrade() {
            // Another page may be open by the time this is told.
            own.open.borrow_mut().take_if(|open| open.page == *popped);
        }
    });
    // Nothing is followed for a window that nobody sees, and a program that ended, as an update
    // ends it, is started again when the user comes back to the window.
    window.connect_suspended_notify(|window| {
        let suspended = window.is_suspended();
        with(|own| if suspended { own.rest() } else { own.follow() });
    });
    window.connect_is_active_notify(|window| {
        if window.is_active() {
            with(App::follow);
        }
    });
    window.connect_close_request(|_| {
        with(App::rest);
        APP.set(None);
        glib::Propagation::Proceed
    });
    window.present();
    own.follow();
}

/// The row of the subsystem at `kind` in [`KINDS`], which shows once its version is known.
fn update_row(kind: usize) -> UpdateRow {
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    button.connect_clicked(move |_| with(|own| own.update(kind)));
    let row = adw::ActionRow::builder().visible(false).build();
    row.add_suffix(&button);
    UpdateRow { row, button }
}

fn kernel_row(kind: &'static KernelKind) -> KernelRow {
    let button = gtk::Button::builder().valign(gtk::Align::Center).build();
    button.connect_clicked(move |_| with(|own| own.press_kernel(kind)));
    let row = adw::ActionRow::builder().title(kind.name).build();
    row.add_suffix(&button);
    KernelRow { kind, row, button }
}

fn text_button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .build()
}

fn dim_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class("dim-label");
    label
}

/// A row that opens something.
fn link_row(texts: &Texts, title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(markup(&texts.get(title)))
        .subtitle(markup(&texts.get(subtitle)))
        .activatable(true)
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    row
}

/// Asks before something that cannot be taken back, and does `then` when the user agrees.
fn confirm(own: &App, title: &str, text: &str, action: &str, then: impl Fn() + 'static) {
    let dialog = adw::MessageDialog::new(Some(&own.window), Some(title), Some(text));
    dialog.add_response("cancel", &own.texts.get("Cancel"));
    dialog.add_response("ok", action);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "ok" {
            then();
        }
    });
    dialog.present();
}

fn show_update(texts: &Texts, kind: usize, source: &Source, shown: &UpdateRow) {
    let title = source.update.title(KINDS[kind].tag);
    shown.row.set_visible(source.report.is_some());
    shown.row.set_title(&markup(&title));
    let text = source.update.text(texts);
    let marked = markup(&text);
    if shown.row.subtitle().unwrap_or_default() != marked {
        shown.row.set_subtitle(&marked);
        // The focus stays on the button, so a screen reader is told.
        if shown.row.is_mapped() {
            announce(&shown.row, &text);
        }
    }
    let button = source.update.button(texts);
    shown.button.set_label(&button);
    name(&shown.button, &texts.fill("Item_Name", &[&button, &title]));
    shown.button.set_sensitive(!source.update.is_busy());
}

/// Opens the page that has the installers of the kinds that are their kernels alone.
fn open_releases() -> Result<(), String> {
    gio::AppInfo::launch_default_for_uri(RELEASES, None::<&gio::AppLaunchContext>)
        .map_err(|why| why.message().to_owned())
}

/// Starts a program in a window of the desktop's terminal program.
fn start_in_terminal(program: &str) -> Result<(), String> {
    let flags = gio::AppInfoCreateFlags::NEEDS_TERMINAL;
    gio::AppInfo::create_from_commandline(program, None, flags)
        .and_then(|app| app.launch(&[], None::<&gio::AppLaunchContext>))
        .map_err(|why| why.message().to_owned())
}

/// Does `what` with the window, if it is still there.
fn with(what: impl FnOnce(&Rc<App>)) {
    let own = APP.with_borrow(Clone::clone);
    if let Some(own) = &own {
        what(own);
    }
}

/// Has a screen reader say something that took no focus. GTK can since 4.14, and the app is built
/// for 4.12, so the function is looked for when the app runs; an older GTK says nothing.
fn announce(widget: &impl IsA<gtk::Accessible>, text: &str) {
    use glib::translate::ToGlibPtr;
    use std::ffi::{c_char, c_int, CString};
    type Announce = unsafe extern "C" fn(*mut gtk::ffi::GtkAccessible, *const c_char, c_int);
    const HIGH: c_int = 2;
    // SAFETY: it only looks the name up in what the process has loaded.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"gtk_accessible_announce".as_ptr()) };
    let Ok(text) = CString::new(text) else { return };
    if found.is_null() {
        return;
    }
    // SAFETY: this is the type GTK gives the function of that name.
    let announce = unsafe { std::mem::transmute::<*mut libc::c_void, Announce>(found) };
    let widget: &gtk::Accessible = widget.upcast_ref();
    // SAFETY: the widget and the text live through the call, and GTK copies the text.
    unsafe { announce(widget.to_glib_none().0, text.as_ptr(), HIGH) };
}

fn name(widget: &impl IsA<gtk::Accessible>, label: &str) {
    widget.update_property(&[gtk::accessible::Property::Label(label)]);
}

impl App {
    /// Follows each subsystem whose program does not run.
    fn follow(self: &Rc<Self>) {
        self.show_kernels();
        let mut failed = false;
        for (kind, source) in self.sources.borrow_mut().iter_mut().enumerate() {
            if source.following.is_some() {
                continue;
            }
            source.round += 1;
            let round = source.round;
            let told = move |line: Option<String>| {
                glib::MainContext::default()
                    .invoke(move || with(|own| own.told(kind, round, line.as_deref())));
            };
            match source.program.follow(told) {
                Ok(following) => {
                    source.following = Some(following);
                    source.missing = None;
                }
                Err(why) => {
                    source.missing = Some(why);
                    failed = true;
                }
            }
        }
        if failed {
            self.show();
        }
    }

    fn rest(self: &Rc<Self>) {
        for source in self.sources.borrow_mut().iter_mut() {
            source.round += 1;
            source.following = None;
        }
    }

    fn told(self: &Rc<Self>, kind: usize, round: u64, line: Option<&str>) {
        {
            let mut sources = self.sources.borrow_mut();
            let Some(source) = sources.get_mut(kind).filter(|one| one.round == round) else {
                return;
            };
            match line {
                None => {
                    source.following = None;
                    return;
                }
                // A line that is no report changes nothing of what is shown.
                Some(line) => match Report::parse(line) {
                    Some(report) => {
                        source.update.told(&report);
                        source.report = Some(report);
                    }
                    None => return,
                },
            }
        }
        self.show();
    }

    /// Every system, each kind's together.
    fn instances(&self) -> Vec<(Key, Instance)> {
        let sources = self.sources.borrow();
        let of = |(kind, source): (usize, &Source)| {
            let all = source.report.iter().flat_map(|report| &report.instances);
            all.map(move |one| ((kind, one.id.clone()), one.clone()))
                .collect::<Vec<_>>()
        };
        sources.iter().enumerate().flat_map(of).collect()
    }

    fn show(self: &Rc<Self>) {
        let instances = self.instances();
        self.show_coming(&instances);
        self.show_list(&instances);
        self.show_banner(instances.is_empty());
        self.show_updates();
        let gone = {
            let open = self.open.borrow();
            open.as_ref().is_some_and(|page| {
                match instances.iter().find(|(key, _)| *key == page.key) {
                    Some((_, instance)) => {
                        page.show(self, instance);
                        false
                    }
                    None => true,
                }
            })
        };
        // The page of a system that was removed.
        if gone {
            self.navigation.pop();
        }
        // Whoever has no system yet is shown what there is, once.
        if let Some(guide) = self.first_guide() {
            self.show_guide(Some(guide));
        }
    }

    /// Whether it is known that nothing is installed.
    fn is_empty(&self) -> bool {
        let sources = self.sources.borrow();
        self.coming.borrow().is_empty()
            && sources
                .iter()
                .all(|one| (one.report.as_ref()).is_some_and(|report| report.instances.is_empty()))
    }

    /// The first kind of which a system can be installed, and what it says.
    fn offering(&self) -> Option<(usize, Report)> {
        let sources = self.sources.borrow();
        let reports = sources.iter().map(|one| one.report.as_ref()).enumerate();
        let mut offering = reports.filter_map(|(kind, report)| Some((kind, report?)));
        offering
            .find(|(_, report)| !report.offered.is_empty())
            .map(|(kind, report)| (kind, report.clone()))
    }

    /// Another system can be installed, one at a time.
    fn can_install(&self) -> bool {
        let coming = self.coming.borrow();
        self.offering().is_some() && !coming.iter().any(|(_, one, _)| one.is_installing())
    }

    /// The guide that opens by itself now: DSX's for who has no system, and never twice.
    fn first_guide(&self) -> Option<Guide> {
        let wants = !self.guided.get()
            && self.is_empty()
            && (self.offering()).is_some_and(|(_, report)| !report.guided);
        wants.then(|| self.guide_again())
    }

    /// DSX's guide, as often as the user asks for it.
    fn guide_again(&self) -> Guide {
        self.guided.set(true);
        let offered =
            |one: &&KernelKind| one.is_offered(std::env::consts::ARCH) && !one.is_installed();
        Guide::of_dsx(&self.texts, KERNELS.iter().filter(offered).collect())
    }

    /// The guide that installs another system, or none when there is none to install.
    fn new_system(&self, folder: Option<String>) -> Option<Guide> {
        let (_, report) = self.offering().filter(|_| self.can_install())?;
        Guide::of_new(
            &self.texts,
            &report.offered,
            &report.offered_user,
            folder,
            size_text,
        )
    }

    fn guide_of(&self, key: &Key) -> Option<Guide> {
        let instance = now(self, key)?;
        let sources = self.sources.borrow();
        let report = sources[key.0].report.as_ref()?;
        Some(Guide::of_instance(
            &self.texts,
            &instance,
            &report.offered_user,
        ))
    }

    fn show_guide(self: &Rc<Self>, guide: Option<Guide>) {
        if let Some(open) = self.guide.borrow().as_ref() {
            open.present();
            return;
        }
        if let Some(guide) = guide {
            let window = guide::GuideWindow::new(self, guide);
            self.guide.replace(Some(window.clone()));
            window.present();
        }
    }

    /// Keeps that the first settings of DSX, or of a system, need not open by themselves again.
    fn keep_guided(self: &Rc<Self>, instance: Option<&str>) {
        let kind = self.offering().map_or(0, |(kind, _)| kind);
        let words = ["guided".to_owned()].into_iter();
        let words = words.chain(instance.map(str::to_owned)).collect();
        self.change(kind, words);
    }

    fn show_kernels(&self) {
        let texts = &self.texts;
        for one in &self.kernels {
            let installed = one.kind.is_installed();
            let offered = one.kind.is_offered(std::env::consts::ARCH);
            let (state, label) = match (installed, offered) {
                (true, _) => ("Kernel_Installed", "Kernel_Start"),
                (false, true) => ("Kernel_Offered", "Install"),
                (false, false) => ("Kernel_None", "Install"),
            };
            let about = texts.get(&format!("About_{}", one.kind.tag));
            let text = format!("{about}\n{}", texts.get(state));
            one.row.set_subtitle(&markup(&text));
            // Without an installer there is nothing to press.
            one.button.set_visible(installed || offered);
            let label = texts.get(label);
            one.button.set_label(&label);
            name(
                &one.button,
                &texts.fill("Item_Name", &[&label, one.kind.name]),
            );
        }
    }

    fn press_kernel(self: &Rc<Self>, kind: &'static KernelKind) {
        let done = match kind.is_installed() {
            true => start_in_terminal(kind.program),
            false => open_releases(),
        };
        if let Err(why) = done {
            self.refuse(&why);
        }
    }

    /// Shows the systems that are being installed. One that is there already is let go of, whether or not its
    /// program ended yet.
    fn show_coming(&self, instances: &[(Key, Instance)]) {
        self.coming.borrow_mut().retain(|(kind, one, row)| {
            let key = (*kind, one.offered.id.clone());
            let there = instances.iter().any(|(own, _)| *own == key);
            if there {
                self.list.remove(&row.row);
            }
            !there
        });
        for (_, one, row) in self.coming.borrow().iter() {
            row.show(&self.texts, one);
        }
        self.install.set_sensitive(self.can_install());
    }

    /// Takes one that is not being installed any more out of the list.
    fn forget(&self, id: &str) {
        self.coming.borrow_mut().retain(|(_, one, row)| {
            let stays = one.offered.id != id;
            if !stays {
                self.list.remove(&row.row);
            }
            stays
        });
    }

    /// How far the install of a system is, in words.
    fn install_text(&self, id: &str) -> Option<String> {
        let coming = self.coming.borrow();
        let one = coming.iter().find(|(_, one, _)| one.offered.id == id);
        one.map(|(_, one, _)| one.text(&self.texts))
    }

    /// Installs a system, and gives why it was not. One that failed stays in the list with its reason, until
    /// the user tries again or closes it.
    async fn install(
        self: &Rc<Self>,
        kind: usize,
        offered: Offered,
        folder: Option<String>,
    ) -> Result<(), String> {
        let busy = (self.coming.borrow().iter()).any(|(_, one, _)| one.is_installing());
        if busy {
            return Err(self.texts.get("Install_Busy"));
        }
        let id = offered.id.clone();
        self.forget(&id);
        let one = Installation::new(offered, folder);
        let (words, stop) = (one.words(), one.stop.clone());
        let row = ComingRow::new(&self.texts, &one);
        self.list.add(&row.row);
        self.coming.borrow_mut().push((kind, one, row));
        self.show();
        let program = self.sources.borrow()[kind].program.clone();
        let told = {
            let id = id.clone();
            move |line: String| {
                let id = id.clone();
                glib::MainContext::default()
                    .invoke(move || with(|own| own.install_told(&id, &line)));
            }
        };
        let ended = gio::spawn_blocking(move || program.work(&words, &stop, told)).await;
        let ended = ended.unwrap_or_else(|_| Err(self.texts.get("Install_Stopped")));
        // It is there no more when its system is in the list already.
        let mut stays = false;
        let mut why = ended.clone();
        for (_, one, _) in self.coming.borrow_mut().iter_mut() {
            if one.offered.id == id {
                (stays, why) = one.ended(ended.clone(), &self.texts);
            }
        }
        if !stays {
            self.forget(&id);
        }
        self.show();
        why
    }

    fn install_told(self: &Rc<Self>, id: &str, line: &str) {
        for (_, one, row) in self.coming.borrow_mut().iter_mut() {
            if one.offered.id == id {
                one.told(line);
                row.show(&self.texts, one);
            }
        }
        if let Some(guide) = self.guide.borrow().as_ref() {
            guide.told(self);
        }
    }

    fn cancel_install(&self, id: &str) {
        for (_, one, row) in self.coming.borrow_mut().iter_mut() {
            if one.offered.id == id {
                one.cancel();
                row.show(&self.texts, one);
            }
        }
    }

    /// Tries again, where it was to be.
    fn install_again(self: &Rc<Self>, id: &str) {
        let failed = {
            let coming = self.coming.borrow();
            let one = coming.iter().find(|(_, one, _)| one.offered.id == id);
            one.map(|(kind, one, _)| (*kind, one.offered.clone(), one.folder.clone()))
        };
        let own = self.clone();
        if let Some((kind, offered, folder)) = failed {
            glib::spawn_future_local(async move {
                // Its row says how it went.
                let _ = own.install(kind, offered, folder).await;
            });
        }
    }

    /// Has a system's program do these one after the other until one is refused, with everything else of the
    /// system waiting.
    fn while_busy(self: &Rc<Self>, key: &Key, all: Vec<Vec<String>>) {
        if !self.busy.borrow_mut().insert(key.clone()) {
            return;
        }
        self.show();
        let program = self.sources.borrow()[key.0].program.clone();
        let (own, key) = (self.clone(), key.clone());
        glib::spawn_future_local(async move {
            let done = gio::spawn_blocking(move || {
                all.iter()
                    .try_for_each(|words| program.run(words).map(drop))
            })
            .await;
            own.busy.borrow_mut().remove(&key);
            own.removed.borrow_mut().remove(&key);
            own.show();
            if let Ok(Err(why)) = done {
                own.refuse(&why);
            }
        });
    }

    fn remove(self: &Rc<Self>, key: &Key) {
        let Some(instance) = now(self, key) else {
            return;
        };
        let (own, key) = (Rc::downgrade(self), key.clone());
        confirm(
            self,
            &self.texts.fill("Remove_Title", &[&instance.name]),
            &self.texts.get("Remove_Text"),
            &self.texts.get("Remove_Do"),
            move || {
                if let Some(own) = own.upgrade() {
                    own.removed.borrow_mut().insert(key.clone());
                    own.while_busy(&key, vec![instance.simply("remove")]);
                }
            },
        );
    }

    fn show_banner(&self, none: bool) {
        let sources = self.sources.borrow();
        let missing = sources.iter().find_map(|source| source.missing.clone());
        let unreachable =
            (sources.iter()).any(|one| one.report.as_ref().is_some_and(|one| one.unreachable));
        let known = sources.iter().all(|source| source.report.is_some());
        (self.empty).set_visible(none && known && self.coming.borrow().is_empty());
        let text = match missing {
            Some(why) => Some(
                self.texts
                    .fill("Notice", &[&self.texts.get("Missing_Title"), &why]),
            ),
            None if unreachable => Some(self.texts.get("Unreachable_Text")),
            None => None,
        };
        if let Some(text) = &text {
            let title = markup(text);
            let new = !self.banner.is_revealed() || self.banner.title() != title;
            self.banner.set_title(&title);
            if new {
                announce(&self.banner, text);
            }
        }
        self.banner.set_revealed(text.is_some());
    }

    fn show_updates(&self) {
        let sources = self.sources.borrow();
        for (kind, (row, source)) in self.updates.iter().zip(sources.iter()).enumerate() {
            show_update(&self.texts, kind, source, row);
        }
    }

    /// Does what the button of a subsystem's version says.
    fn update(self: &Rc<Self>, kind: usize) {
        let (program, words) = {
            let mut sources = self.sources.borrow_mut();
            let Some(words) = sources[kind].update.press() else {
                return;
            };
            (sources[kind].program.clone(), words)
        };
        self.show();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let done = gio::spawn_blocking(move || program.run(&words)).await;
            if let (Some(own), Ok(ended)) = (weak.upgrade(), done) {
                own.sources.borrow_mut()[kind].update.done(ended);
                own.show();
            }
        });
    }

    fn show_list(self: &Rc<Self>, instances: &[(Key, Instance)]) {
        let mut entries = self.entries.borrow_mut();
        // The rows stay while the systems do, so that the keyboard's focus stays too.
        if !entries
            .iter()
            .map(|(key, _)| key)
            .eq(instances.iter().map(|(key, _)| key))
        {
            for (_, entry) in entries.drain(..) {
                self.list.remove(&entry.row);
            }
            for (key, _) in instances {
                let entry = self.entry(key);
                self.list.add(&entry.row);
                entries.push((key.clone(), entry));
            }
        }
        for ((_, entry), ((kind, _), instance)) in entries.iter().zip(instances) {
            entry.row.set_title(&markup(&instance.name));
            let mut about = self.texts.get(&format!("Kind_{}", KINDS[*kind].tag));
            if !instance.problem.is_empty() {
                about = format!("{about}\n{}", instance.problem);
            }
            entry.row.set_subtitle(&markup(&about));
            let key = (*kind, instance.id.clone());
            let state = match self.removed.borrow().contains(&key) {
                true => self.texts.get("Removing"),
                false => instance.state_text(&self.texts),
            };
            entry.state.set_label(&state);
            (entry.remove).set_sensitive(!self.busy.borrow().contains(&key));
            let remove = self.texts.get("Remove");
            name(
                &entry.remove,
                &self.texts.fill("Item_Name", &[&remove, &instance.name]),
            );
        }
    }

    fn entry(self: &Rc<Self>, key: &Key) -> Entry {
        let state = gtk::Label::new(None);
        state.add_css_class("dim-label");
        let row = adw::ActionRow::builder().activatable(true).build();
        row.add_suffix(&state);
        let remove = gtk::Button::from_icon_name("user-trash-symbolic");
        remove.add_css_class("flat");
        remove.set_valign(gtk::Align::Center);
        remove.set_tooltip_text(Some(&self.texts.get("Remove")));
        row.add_suffix(&remove);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        {
            let (weak, key) = (Rc::downgrade(self), key.clone());
            remove.connect_clicked(move |_| {
                if let Some(own) = weak.upgrade() {
                    own.remove(&key);
                }
            });
        }
        let (weak, key) = (Rc::downgrade(self), key.clone());
        row.connect_activated(move |_| {
            if let Some(own) = weak.upgrade() {
                own.open(&key);
            }
        });
        Entry { row, state, remove }
    }

    fn open(self: &Rc<Self>, key: &Key) {
        let all = self.instances();
        let Some((key, instance)) = all.into_iter().find(|(own, _)| own == key) else {
            return;
        };
        let page = System::new(self, key.clone(), &instance);
        page.show(self, &instance);
        self.navigation.push(&page.page);
        self.open.replace(Some(page));
        // Its first settings open with it the first time.
        if !instance.guided {
            self.show_guide(self.guide_of(&key));
        }
    }

    /// Has a system's program make a change. It is told as any other change is; one that was
    /// refused is said, and everything is shown as it still is.
    fn change(self: &Rc<Self>, kind: usize, words: Vec<String>) {
        self.change_then(kind, words, || {});
    }

    /// The same, and calls `ended` when it was made or refused.
    fn change_then(
        self: &Rc<Self>,
        kind: usize,
        words: Vec<String>,
        ended: impl FnOnce() + 'static,
    ) {
        let program = self.sources.borrow()[kind].program.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let done = gio::spawn_blocking(move || program.run(&words)).await;
            if let (Some(own), Ok(Err(why))) = (weak.upgrade(), done) {
                own.refuse(&why);
            }
            ended();
        });
    }

    fn refuse(self: &Rc<Self>, why: &str) {
        let title = self.texts.get("Error_Title");
        let text = self.texts.fill("Notice", &[&title, why]);
        self.toasts.add_toast(adw::Toast::new(&markup(&text)));
        announce(&self.toasts, &text);
        self.show();
        // What was typed or switched goes back.
        if let Some(page) = self.open.borrow().as_ref() {
            page.reset();
        }
    }
}

/// Some of a system's settings, as a page shows them.
struct Options {
    group: adw::PreferencesGroup,
    rows: RefCell<BTreeMap<String, OptionRow>>,
}

impl Options {
    fn new(texts: &Texts, title: &str, text: &str) -> Options {
        Options {
            group: group(texts, title, text),
            rows: RefCell::default(),
        }
    }

    fn show(&self, app: &Rc<App>, key: &Key, settings: &[Setting]) {
        self.group.set_visible(!settings.is_empty());
        show_options(app, key, &self.group, &mut self.rows.borrow_mut(), settings);
    }
}

/// A group with a title, unless it is empty, and what it is about.
fn group(texts: &Texts, title: &str, text: &str) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    if !title.is_empty() {
        group.set_title(&markup(&texts.get(title)));
    }
    if !text.is_empty() {
        group.set_description(Some(&markup(&texts.get(text))));
    }
    group
}

/// The settings of one system: its pages, and the sidebar that opens them.
struct System {
    key: Key,
    page: adw::NavigationPage,
    /// The pages by their place in the sidebar.
    rows: Vec<(Page, gtk::ListBoxRow)>,
    shown: Rc<Cell<Page>>,
    problem: adw::PreferencesGroup,
    state: gtk::Label,
    working: gtk::Spinner,
    start: gtk::Button,
    stop: gtk::Button,
    default: Rc<SwitchRow>,
    general: Options,
    user: Options,
    network: Options,
    gpu: Options,
    ports: adw::PreferencesGroup,
    no_ports: adw::ActionRow,
    port_rows: RefCell<BTreeMap<(u16, bool), Rc<PortRow>>>,
    folders: adw::PreferencesGroup,
    share_rows: RefCell<BTreeMap<String, Rc<SwitchRow>>>,
    folder_rows: RefCell<BTreeMap<String, adw::ActionRow>>,
    desktops: adw::PreferencesGroup,
    desktop_rows: RefCell<BTreeMap<String, Rc<DesktopRow>>>,
    features: FeatureList,
    storage: Storage,
    memory: MemoryGroups,
    update: UpdateRow,
    /// The state it was in when it was asked last what it takes.
    asked_in: RefCell<String>,
}

impl System {
    fn new(app: &Rc<App>, key: Key, instance: &Instance) -> System {
        let texts = &app.texts;
        let problem = adw::PreferencesGroup::new();
        let about_state = adw::PreferencesGroup::new();
        let row = adw::ActionRow::builder()
            .title(markup(&texts.get("State_Title")))
            .subtitle(markup(&texts.get("State_Text")))
            .build();
        let working = gtk::Spinner::new();
        name(&working, &texts.get("State_Title"));
        let state = dim_label();
        let (start, stop) = (
            text_button(&texts.get("Start")),
            text_button(&texts.get("Stop")),
        );
        row.add_suffix(&working);
        row.add_suffix(&state);
        row.add_suffix(&start);
        row.add_suffix(&stop);
        about_state.add(&row);
        {
            let stops = key.clone();
            let (weak, key) = (Rc::downgrade(app), key.clone());
            start.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    start_system(&app, &key);
                }
            });
            let (weak, key) = (Rc::downgrade(app), stops);
            stop.connect_clicked(move |_| {
                let Some(app) = weak.upgrade() else { return };
                if let Some(instance) = now(&app, &key) {
                    app.while_busy(&key, vec![instance.simply("stop")]);
                }
            });
        }
        let default = SwitchRow::new(app, &key, &texts.get("Default_Title"), |instance, _| {
            instance.make_default()
        });
        (default.row).set_subtitle(&markup(&texts.get("Default_Text")));
        about_state.add(&default.row);
        let general = Options::new(texts, "Options_Title", "Options_Text");
        let again = group(texts, "Guide_Section", "");
        let again_row = link_row(texts, "Guide_Again", "Guide_AgainText");
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            again_row.connect_activated(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.show_guide(app.guide_of(&key));
                }
            });
        }
        again.add(&again_row);

        let desktops = group(texts, "", "Desktops_Text");
        let user = Options::new(texts, "", "User_Text");
        let ports = group(texts, "Ports_Title", "Ports_Text");
        let no_ports = adw::ActionRow::builder()
            .title(markup(&texts.get("Ports_Empty")))
            .build();
        ports.add(&no_ports);
        let network = Options::new(texts, "Network_Title", "Options_Text");
        let gpu = Options::new(texts, "Gpu_Title", "Gpu_Text");
        let folders = group(texts, "", "Folders_Text");
        let add = gtk::Button::from_icon_name("list-add-symbolic");
        add.add_css_class("flat");
        add.set_valign(gtk::Align::Center);
        add.set_tooltip_text(Some(&texts.get("Folder_Add")));
        name(&add, &texts.get("Folder_Add"));
        folders.set_header_suffix(Some(&add));
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            add.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    add_folder(&app, &key);
                }
            });
        }
        let features = FeatureList::new(app, &key);
        let storage = Storage::new(app, &key);
        let memory = MemoryGroups::new(app);
        let updates = group(texts, "", "Updates_Text");
        let update = update_row(key.0);
        updates.add(&update.row);
        let about = about_group(app, &key, instance);

        let contents: Vec<(Page, Vec<&adw::PreferencesGroup>)> = vec![
            (
                Page::General,
                vec![&problem, &about_state, &general.group, &again],
            ),
            (Page::Desktops, vec![&desktops]),
            (Page::User, vec![&user.group]),
            (Page::Folders, vec![&folders]),
            (Page::Network, vec![&ports, &network.group]),
            (
                Page::Features,
                vec![
                    &gpu.group,
                    &features.about,
                    &features.search,
                    &features.list,
                ],
            ),
            (
                Page::Storage,
                vec![&storage.used, &storage.files, &storage.attached],
            ),
            (
                Page::Memory,
                vec![
                    &memory.all,
                    &memory.by_owner,
                    &memory.by_content,
                    &memory.desktops,
                ],
            ),
            (Page::Updates, vec![&updates]),
            (Page::About, vec![&about]),
        ];
        let split = adw::NavigationSplitView::new();
        split.set_min_sidebar_width(244.0);
        split.set_max_sidebar_width(244.0);
        let list = gtk::ListBox::new();
        list.add_css_class("navigation-sidebar");
        let mut rows = Vec::new();
        let mut pages = Vec::new();
        for (page, groups) in contents {
            let title = texts.get(page.title());
            let line = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            line.set_margin_top(6);
            line.set_margin_bottom(6);
            line.append(&gtk::Image::from_icon_name(page.icon()));
            let label = gtk::Label::builder()
                .label(&title)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            line.append(&label);
            let row = gtk::ListBoxRow::builder().child(&line).build();
            list.append(&row);
            rows.push((page, row));
            let content = adw::PreferencesPage::new();
            for group in groups {
                content.add(group);
            }
            let view = adw::ToolbarView::new();
            view.add_top_bar(&adw::HeaderBar::new());
            view.set_content(Some(&content));
            pages.push(adw::NavigationPage::new(&view, &title));
        }
        let shown = Rc::new(Cell::new(Page::General));
        split.set_content(pages.first());
        {
            let (weak, split, shown) = (Rc::downgrade(app), split.clone(), shown.clone());
            list.connect_row_selected(move |_, row| {
                let Some(at) = row.and_then(|row| usize::try_from(row.index()).ok()) else {
                    return;
                };
                if let (Some(page), Some(own)) = (Page::ALL.get(at), pages.get(at)) {
                    shown.set(*page);
                    split.set_content(Some(own));
                    split.set_show_content(true);
                }
                if let Some(app) = weak.upgrade() {
                    if let Some(open) = app.open.borrow().as_ref() {
                        open.ask_usage(&app);
                    }
                }
            });
        }
        if let Some((_, first)) = rows.first() {
            list.select_row(Some(first));
        }
        split.set_show_content(false);
        // The button that goes back to the list is the sidebar's: this page is on the window's own stack.
        let sidebar = adw::ToolbarView::new();
        sidebar.add_top_bar(&adw::HeaderBar::new());
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&list)
            .build();
        sidebar.set_content(Some(&scroll));
        split.set_sidebar(Some(&adw::NavigationPage::new(&sidebar, &instance.name)));
        // It folds into one column on a narrow window.
        let folds = adw::BreakpointBin::builder()
            .width_request(300)
            .height_request(300)
            .child(&split)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            640.0,
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        folds.add_breakpoint(narrow);
        System {
            key,
            page: adw::NavigationPage::new(&folds, &instance.name),
            rows,
            shown,
            problem,
            state,
            working,
            start,
            stop,
            default,
            general,
            user,
            network,
            gpu,
            ports,
            no_ports,
            port_rows: RefCell::default(),
            folders,
            share_rows: RefCell::default(),
            folder_rows: RefCell::default(),
            desktops,
            desktop_rows: RefCell::default(),
            features,
            storage,
            memory,
            update,
            asked_in: RefCell::default(),
        }
    }

    /// Asks what the system takes while a page shows it: as the page opens, as the system starts or stops, and
    /// when the user asks. Nothing tells how much a running program takes at each change.
    fn ask_usage(&self, app: &Rc<App>) {
        if !matches!(self.shown.get(), Page::Storage | Page::Memory) {
            return;
        }
        let Some(instance) = now(app, &self.key) else {
            return;
        };
        self.asked_in.replace(instance.state.clone());
        let program = app.sources.borrow()[self.key.0].program.clone();
        let (weak, key) = (Rc::downgrade(app), self.key.clone());
        glib::spawn_future_local(async move {
            let printed = gio::spawn_blocking(move || program.run(&instance.usage())).await;
            let Some(app) = weak.upgrade() else { return };
            let Ok(printed) = printed else { return };
            match printed.and_then(|printed| Usage::parse(&printed)) {
                Ok(usage) => {
                    let open = app.open.borrow();
                    if let Some(open) = open.as_ref().filter(|open| open.key == key) {
                        open.storage.show_usage(&usage);
                        open.memory.show(&app.texts, &usage);
                    }
                }
                Err(why) => app.refuse(&why),
            }
        });
    }

    fn show(&self, app: &Rc<App>, instance: &Instance) {
        let texts = &app.texts;
        self.problem.set_visible(!instance.problem.is_empty());
        self.problem.set_title(&markup(&texts.get("Problem_Title")));
        (self.problem).set_description(Some(&markup(&instance.problem)));
        self.state.set_label(&instance.state_text(texts));
        let busy = app.busy.borrow().contains(&self.key);
        let moves = busy || matches!(instance.state.as_str(), "starting" | "stopping");
        self.working.set_visible(moves);
        self.working.set_spinning(moves);
        let stopped = instance.state == "stopped";
        (self.start).set_label(&texts.get(if stopped { "Start" } else { "Restart" }));
        self.start.set_sensitive(!moves);
        self.stop.set_sensitive(!moves && !stopped);
        self.default.show(instance.default);
        // Another one is made the default there, so this one is never turned off.
        self.default.switch.set_sensitive(!instance.default);
        for (page, row) in &self.rows {
            row.set_visible(page.is_shown(instance));
        }
        for (options, page) in [
            (&self.general, Page::General),
            (&self.user, Page::User),
            (&self.network, Page::Network),
            (&self.gpu, Page::Features),
        ] {
            options.show(app, &self.key, &instance.options_of(page));
        }
        self.storage.show(instance, busy);
        self.storage.show_attached(app, self.key.0, instance);
        if let Some(source) = app.sources.borrow().get(self.key.0) {
            show_update(texts, self.key.0, source, &self.update);
        }
        if *self.asked_in.borrow() != instance.state {
            self.ask_usage(app);
        }
        self.show_desktops(app, instance);
        self.show_ports(app, instance);
        self.show_folders(app, instance);
        (self.features).show(app, &self.key, instance.features.as_ref());
    }

    fn show_desktops(&self, app: &Rc<App>, instance: &Instance) {
        let mut rows = self.desktop_rows.borrow_mut();
        rows.retain(|id, row| {
            let stays = instance.desktops.iter().any(|one| one.id == *id);
            if !stays {
                self.desktops.remove(&row.row);
            }
            stays
        });
        for desktop in &instance.desktops {
            let row = rows.entry(desktop.id.clone()).or_insert_with(|| {
                let row = DesktopRow::new(app, &self.key, desktop);
                self.desktops.add(&row.row);
                row
            });
            row.show(app, desktop);
        }
    }

    fn show_ports(&self, app: &Rc<App>, instance: &Instance) {
        let mut rows = self.port_rows.borrow_mut();
        rows.retain(|port, row| {
            let stays = instance.ports.iter().any(|one| one.id() == *port);
            if !stays {
                self.ports.remove(&row.row);
            }
            stays
        });
        for port in &instance.ports {
            let row = rows.entry(port.id()).or_insert_with(|| {
                let row = PortRow::new(app, &self.key, port);
                self.ports.add(&row.row);
                row
            });
            row.show(app, port);
        }
        self.no_ports.set_visible(rows.is_empty());
    }

    fn show_folders(&self, app: &Rc<App>, instance: &Instance) {
        let mut shares = self.share_rows.borrow_mut();
        for share in &instance.shares {
            if !shares.contains_key(&share.name) {
                let title = app.texts.get(&format!("Share_{}", share.name));
                let name = share.name.clone();
                let row = SwitchRow::new(app, &self.key, &title, move |instance, on| {
                    instance.share(&name, on)
                });
                self.folders.add(&row.row);
                shares.insert(share.name.clone(), row);
            }
            shares[&share.name].show(share.on);
        }
        let mut folders = self.folder_rows.borrow_mut();
        folders.retain(|path, row| {
            let stays = instance.folders.contains(path);
            if !stays {
                self.folders.remove(row);
            }
            stays
        });
        for path in &instance.folders {
            if !folders.contains_key(path) {
                let row = folder_row(app, &self.key, path);
                self.folders.add(&row);
                folders.insert(path.clone(), row);
            }
        }
    }

    /// Shows again what each row has, over what was typed or switched.
    fn reset(&self) {
        self.default.show(self.default.on.get());
        let offline = &self.features.offline;
        offline.show(offline.on.get());
        let features = self.features.options.borrow();
        for options in [&self.general, &self.user, &self.network, &self.gpu] {
            options.rows.borrow().values().for_each(OptionRow::reset);
        }
        features.values().for_each(OptionRow::reset);
        self.storage.reset();
        for row in self.port_rows.borrow().values() {
            row.reset();
        }
        for row in self.share_rows.borrow().values() {
            row.show(row.on.get());
        }
    }
}

fn show_options(
    app: &Rc<App>,
    key: &Key,
    group: &adw::PreferencesGroup,
    rows: &mut BTreeMap<String, OptionRow>,
    settings: &[Setting],
) {
    for setting in settings {
        if !rows.contains_key(&setting.name) {
            let row = OptionRow::new(app, key, setting);
            group.add(row.widget());
            rows.insert(setting.name.clone(), row);
        }
        rows[&setting.name].show(setting);
    }
}

/// Starts a system that is off, or one that runs again once the user agrees that its apps close.
fn start_system(app: &Rc<App>, key: &Key) {
    let Some(instance) = now(app, key) else {
        return;
    };
    if instance.state == "stopped" {
        app.while_busy(key, vec![instance.simply("start")]);
        return;
    }
    let (weak, key) = (Rc::downgrade(app), key.clone());
    confirm(
        app,
        &app.texts.fill("Restart_Title", &[&instance.name]),
        &app.texts.get("Restart_Text"),
        &app.texts.get("Restart"),
        move || {
            if let Some(app) = weak.upgrade() {
                let words = vec![instance.simply("stop"), instance.simply("start")];
                app.while_busy(&key, words);
            }
        },
    );
}

/// What the system is, and the versions of what runs it.
fn about_group(app: &Rc<App>, key: &Key, instance: &Instance) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::new();
    let row = |title: &str, value: &str| {
        let label = dim_label();
        label.set_label(value);
        label.set_selectable(true);
        let row = adw::ActionRow::builder().title(markup(title)).build();
        row.add_suffix(&label);
        group.add(&row);
        label
    };
    let texts = &app.texts;
    row(
        "Desktop Subsystem for Everything",
        env!("CARGO_PKG_VERSION"),
    );
    row(&texts.get("About_System"), &instance.name);
    let version = (app.sources.borrow()[key.0].report.as_ref())
        .map(|report| report.version.clone())
        .unwrap_or_default();
    row(&texts.get("About_Version"), &version);
    let kernel = row(&texts.get("About_Kernel"), "");
    let program = app.sources.borrow()[key.0].program.clone();
    glib::spawn_future_local(async move {
        let words = ["--version".to_owned()];
        if let Ok(Ok(printed)) = gio::spawn_blocking(move || program.run(&words)).await {
            kernel.set_label(kernel_of(&printed));
        }
    });
    group
}

/// A system that is being installed, or was not.
struct ComingRow {
    row: adw::ActionRow,
    bar: gtk::ProgressBar,
    cancel: gtk::Button,
    again: gtk::Button,
    close: gtk::Button,
}

impl ComingRow {
    fn new(texts: &Texts, one: &Installation) -> Rc<ComingRow> {
        let title = &one.offered.name;
        let row = adw::ActionRow::builder().title(markup(title)).build();
        let bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(120)
            .build();
        name(&bar, title);
        row.add_suffix(&bar);
        let button = |label: &str, press: fn(&Rc<App>, &str)| {
            let label = texts.get(label);
            let button = text_button(&label);
            name(&button, &texts.fill("Item_Name", &[&label, title]));
            let id = one.offered.id.clone();
            button.connect_clicked(move |_| with(|own| press(own, &id)));
            row.add_suffix(&button);
            button
        };
        let cancel = button("Cancel", |own, id| own.cancel_install(id));
        let again = button("Guide_Retry", |own, id| own.install_again(id));
        let close = button("Close", |own, id| {
            own.forget(id);
            own.show();
        });
        Rc::new(ComingRow {
            row,
            bar,
            cancel,
            again,
            close,
        })
    }

    fn show(&self, texts: &Texts, one: &Installation) {
        let installing = one.is_installing();
        let text = match installing {
            true => format!("{}\n{}", one.text(texts), texts.get("Install_Closing")),
            false => one.text(texts),
        };
        self.row.set_subtitle(&markup(&text));
        self.bar.set_visible(one.fraction().is_some());
        self.bar.set_fraction(one.fraction().unwrap_or_default());
        self.cancel.set_visible(installing);
        self.cancel.set_sensitive(one.can_cancel());
        self.again.set_visible(!installing);
        self.close.set_visible(!installing);
    }
}

/// Where the files of a system are, how much they take, and the most they may.
struct Storage {
    used: adw::PreferencesGroup,
    disk: gtk::Label,
    /// The desktops that have files of their own.
    parts: RefCell<Vec<adw::ActionRow>>,
    files: adw::PreferencesGroup,
    location: adw::ActionRow,
    moves: gtk::Button,
    limit: gtk::Entry,
    shown_limit: RefCell<String>,
    back_up: gtk::Button,
    attached: adw::PreferencesGroup,
    /// Its rows, and what they show.
    attached_rows: RefCell<(Vec<AttachedDisk>, Vec<adw::ActionRow>)>,
}

fn refresh_button(app: &Rc<App>) -> gtk::Button {
    let button = text_button(&app.texts.get("Usage_Refresh"));
    let weak = Rc::downgrade(app);
    button.connect_clicked(move |_| {
        let Some(app) = weak.upgrade() else { return };
        if let Some(open) = app.open.borrow().as_ref() {
            open.ask_usage(&app);
        };
    });
    button
}

impl Storage {
    fn new(app: &Rc<App>, key: &Key) -> Storage {
        let texts = &app.texts;
        let used = adw::PreferencesGroup::new();
        let disk = dim_label();
        let row = adw::ActionRow::builder()
            .title(markup(&texts.get("Storage_Disk")))
            .subtitle(markup(&texts.get("Storage_DiskText")))
            .build();
        row.add_suffix(&disk);
        row.add_suffix(&refresh_button(app));
        used.add(&row);
        let files = group(texts, "Storage_Files", "");
        let location = adw::ActionRow::builder()
            .title(markup(&texts.get("Storage_Location")))
            .subtitle_selectable(true)
            .build();
        let moves = text_button(&texts.get("Storage_Move"));
        location.add_suffix(&moves);
        files.add(&location);
        let limit = gtk::Entry::builder()
            .valign(gtk::Align::Center)
            .width_chars(8)
            .max_width_chars(8)
            .build();
        name(&limit, &texts.get("Storage_Limit"));
        let limits = adw::ActionRow::builder()
            .title(markup(&texts.get("Storage_Limit")))
            .subtitle(markup(&texts.get("Storage_LimitText")))
            .build();
        limits.add_suffix(&limit);
        files.add(&limits);
        let back_up = text_button(&texts.get("Backup_Do"));
        let backups = adw::ActionRow::builder()
            .title(markup(&texts.get("Backup_Title")))
            .subtitle(markup(&texts.get("Backup_Text")))
            .build();
        backups.add_suffix(&back_up);
        files.add(&backups);
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            moves.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    move_system(&app, &key);
                }
            });
        }
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            back_up.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    back_up_system(&app, &key);
                }
            });
        }
        {
            let (weak, key, entry) = (Rc::downgrade(app), key.clone(), limit.clone());
            when_typed(&limit, move || {
                let Some(app) = weak.upgrade() else { return };
                let Some(instance) = now(&app, &key) else {
                    return;
                };
                if let Some(words) = instance.limit_to(&entry.text()) {
                    app.change(key.0, words);
                }
            });
        }
        Storage {
            used,
            disk,
            parts: RefCell::default(),
            files,
            location,
            moves,
            limit,
            shown_limit: RefCell::default(),
            back_up,
            attached: group(texts, "Storage_Attached", ""),
            attached_rows: RefCell::default(),
        }
    }

    fn show(&self, instance: &Instance, busy: bool) {
        self.location.set_subtitle(&markup(&instance.location));
        self.moves.set_sensitive(!busy);
        self.back_up.set_sensitive(!busy);
        let limit = instance.limit_text();
        // What is being typed stays while something else changes.
        if *self.shown_limit.borrow() != limit {
            self.limit.set_text(&limit);
            self.shown_limit.replace(limit);
        }
    }

    fn reset(&self) {
        let limit = self.shown_limit.borrow().clone();
        self.limit.set_text(&limit);
    }

    /// The disks that it was given, with a button on each that takes it away.
    fn show_attached(&self, app: &Rc<App>, kind: usize, instance: &Instance) {
        self.attached.set_visible(!instance.disks.is_empty());
        let mut now = self.attached_rows.borrow_mut();
        if now.0 == instance.disks {
            return;
        }
        for row in now.1.drain(..) {
            self.attached.remove(&row);
        }
        let label = app.texts.get("Storage_Detach");
        for disk in &instance.disks {
            let row = adw::ActionRow::builder()
                .title(markup(&disk.disk))
                .subtitle(markup(&disk.place()))
                .build();
            let detach = text_button(&label);
            name(&detach, &app.texts.fill("Item_Name", &[&label, &disk.disk]));
            row.add_suffix(&detach);
            let (weak, words) = (Rc::downgrade(app), disk.detach());
            detach.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    app.change(kind, words.clone());
                }
            });
            self.attached.add(&row);
            now.1.push(row);
        }
        now.0.clone_from(&instance.disks);
    }

    fn show_usage(&self, usage: &Usage) {
        self.disk.set_label(&size_text(usage.disk));
        let parts = usage.desktops.iter();
        let parts = parts.map(|part| (part.name.clone(), size_text(part.disk)));
        show_values(&self.used, &self.parts, parts);
    }
}

/// Has `rows` of a group be these titles with their values.
fn show_values(
    group: &adw::PreferencesGroup,
    rows: &RefCell<Vec<adw::ActionRow>>,
    values: impl Iterator<Item = (String, String)>,
) {
    let mut rows = rows.borrow_mut();
    for row in rows.drain(..) {
        group.remove(&row);
    }
    for (title, value) in values {
        let label = dim_label();
        label.set_label(&value);
        let row = adw::ActionRow::builder().title(markup(&title)).build();
        row.add_suffix(&label);
        group.add(&row);
        rows.push(row);
    }
}

/// How much of this computer's memory a system uses.
struct MemoryGroups {
    all: adw::PreferencesGroup,
    total: gtk::Label,
    row: adw::ActionRow,
    by_owner: adw::PreferencesGroup,
    own: gtk::Label,
    shared: gtk::Label,
    by_content: adw::PreferencesGroup,
    anonymous: gtk::Label,
    file: gtk::Label,
    desktops: adw::PreferencesGroup,
    parts: RefCell<Vec<adw::ActionRow>>,
}

impl MemoryGroups {
    fn new(app: &Rc<App>) -> MemoryGroups {
        let texts = &app.texts;
        let value = |group: &adw::PreferencesGroup, title: &str, text: &str| {
            let label = dim_label();
            let row = adw::ActionRow::builder()
                .title(markup(&texts.get(title)))
                .build();
            if !text.is_empty() {
                row.set_subtitle(&markup(&texts.get(text)));
            }
            row.add_suffix(&label);
            group.add(&row);
            (row, label)
        };
        let all = group(texts, "", "Memory_Text");
        let (row, total) = value(&all, "Memory_Total", "");
        row.add_suffix(&refresh_button(app));
        let by_owner = group(texts, "Memory_ByOwner", "");
        let (_, own) = value(&by_owner, "Memory_Private", "Memory_PrivateText");
        let (_, shared) = value(&by_owner, "Memory_Shared", "Memory_SharedText");
        let by_content = group(texts, "Memory_ByContent", "");
        let (_, anonymous) = value(&by_content, "Memory_Anonymous", "");
        let (_, file) = value(&by_content, "Memory_File", "Memory_FileText");
        let desktops = group(texts, "Usage_Desktops", "");
        for hidden in [&by_owner, &by_content, &desktops] {
            hidden.set_visible(false);
        }
        MemoryGroups {
            all,
            total,
            row,
            by_owner,
            own,
            shared,
            by_content,
            anonymous,
            file,
            desktops,
            parts: RefCell::default(),
        }
    }

    fn show(&self, texts: &Texts, usage: &Usage) {
        let runs = usage.memory.is_some();
        self.by_owner.set_visible(runs);
        self.by_content.set_visible(runs);
        let text = |kb: u64| size_text(kb << 10);
        match &usage.memory {
            Some(memory) => {
                self.row.set_subtitle("");
                self.total.set_label(&text(memory.all_kb()));
                self.own.set_label(&text(memory.private_kb));
                self.shared.set_label(&text(memory.shared_kb));
                self.anonymous.set_label(&text(memory.anonymous_kb));
                self.file.set_label(&text(memory.file_kb));
            }
            None => {
                self.row.set_subtitle(&markup(&texts.get("Memory_Off")));
                self.total.set_label("");
            }
        }
        self.desktops.set_visible(!usage.desktops.is_empty());
        let used = |memory: &Option<Memory>| match memory {
            Some(memory) => text(memory.all_kb()),
            None => texts.get("State_stopped"),
        };
        let parts = usage.desktops.iter();
        let parts = parts.map(|part| (part.name.clone(), used(&part.memory)));
        show_values(&self.desktops, &self.parts, parts);
    }
}

/// Takes the files of a system to the folder that the user picks, once they agree that it is shut down.
fn move_system(app: &Rc<App>, key: &Key) {
    let (weak, key) = (Rc::downgrade(app), key.clone());
    pick_folder(&app.window, &app.texts.get("Storage_Move"), move |folder| {
        let Some(app) = weak.upgrade() else { return };
        let Some(instance) = now(&app, &key) else {
            return;
        };
        let texts = &app.texts;
        let text = texts.fill("Move_Text", &[&instance.place_in(&folder)]);
        let words = instance.move_to(&folder);
        let (weak, key) = (Rc::downgrade(&app), key.clone());
        confirm(
            &app,
            &texts.get("Move_Title"),
            &text,
            &texts.get("Storage_Move"),
            move || {
                if let Some(app) = weak.upgrade() {
                    app.while_busy(&key, vec![words.clone()]);
                }
            },
        );
    });
}

/// Writes all files of a system to the file that the user names, once they agree that one that runs is shut
/// down.
fn back_up_system(app: &Rc<App>, key: &Key) {
    let Some(instance) = now(app, key) else {
        return;
    };
    let dialog = gtk::FileDialog::builder()
        .title(app.texts.get("Backup_Title"))
        .initial_name(format!("{}.tar.gz", instance.id))
        .build();
    let (weak, key) = (Rc::downgrade(app), key.clone());
    dialog.save(Some(&app.window), gio::Cancellable::NONE, move |chosen| {
        let path = chosen.ok().and_then(|file| file.path());
        let (Some(app), Some(path)) = (weak.upgrade(), path) else {
            return;
        };
        let words = instance.back_up(&path.display().to_string());
        if now(&app, &key).is_some_and(|now| now.state == "stopped") {
            app.while_busy(&key, vec![words]);
            return;
        }
        let texts = &app.texts;
        let (weak, key) = (Rc::downgrade(&app), key.clone());
        confirm(
            &app,
            &texts.get("Backup_Title"),
            &texts.get("Backup_Stops"),
            &texts.get("Backup_Do"),
            move || {
                if let Some(app) = weak.upgrade() {
                    app.while_busy(&key, vec![words.clone()]);
                }
            },
        );
    });
}

/// Asks for a folder, over `window`.
fn pick_folder(window: &impl IsA<gtk::Window>, title: &str, picked: impl FnOnce(String) + 'static) {
    let dialog = gtk::FileDialog::builder().title(title).build();
    dialog.select_folder(Some(window), gio::Cancellable::NONE, move |chosen| {
        let path = chosen.ok().and_then(|folder| folder.path());
        if let Some(path) = path {
            picked(path.display().to_string());
        }
    });
}

/// A desktop that a system has or can have.
struct DesktopRow {
    row: adw::ActionRow,
    add: gtk::Button,
    remove: gtk::Button,
    /// The user pressed the button once, and was told that its files are deleted.
    asks: Cell<bool>,
}

impl DesktopRow {
    fn new(app: &Rc<App>, key: &Key, desktop: &Desktop) -> Rc<DesktopRow> {
        let row = adw::ActionRow::builder()
            .title(markup(&desktop.name))
            .build();
        let button = |label: &str| {
            let label = app.texts.get(label);
            let button = gtk::Button::builder()
                .label(&label)
                .valign(gtk::Align::Center)
                .build();
            name(
                &button,
                &app.texts.fill("Item_Name", &[&label, &desktop.name]),
            );
            row.add_suffix(&button);
            button
        };
        let (add, remove) = (button("Feature_Add"), button("Feature_Remove"));
        let own = Rc::new(DesktopRow {
            row,
            add,
            remove,
            asks: Cell::new(false),
        });
        for (button, adds) in [(&own.add, true), (&own.remove, false)] {
            let (weak, key, id) = (Rc::downgrade(app), key.clone(), desktop.id.clone());
            let row = Rc::downgrade(&own);
            button.connect_clicked(move |button| {
                let (Some(app), Some(row)) = (weak.upgrade(), row.upgrade()) else {
                    return;
                };
                let Some(instance) = now(&app, &key) else {
                    return;
                };
                let desktop = instance.desktops.iter().find(|one| one.id == id);
                let Some(desktop) = desktop else { return };
                let asks = !adds && desktop.deletes_files() && !row.asks.get();
                row.asks.set(asks);
                if !asks {
                    change_by(&app, &key, button, instance.desktop(&id, adds));
                }
                row.show(&app, desktop);
            });
        }
        own
    }

    fn show(&self, app: &App, desktop: &Desktop) {
        let texts = &app.texts;
        let asks = self.asks.get() && desktop.deletes_files();
        self.asks.set(asks);
        let (text, label) = match asks {
            true => (texts.get("Desktop_Deletes"), "Desktop_Delete"),
            false => (desktop.text(texts), "Feature_Remove"),
        };
        self.row.set_subtitle(&markup(&text));
        let label = texts.get(label);
        self.remove.set_label(&label);
        name(
            &self.remove,
            &texts.fill("Item_Name", &[&label, &desktop.name]),
        );
        self.add.set_visible(!desktop.added);
        self.remove.set_visible(desktop.added);
    }
}

/// The features of a system: those that are on this computer, or every one that a search finds.
struct FeatureList {
    about: adw::PreferencesGroup,
    options: RefCell<BTreeMap<String, OptionRow>>,
    offline: Rc<SwitchRow>,
    always: gtk::Label,
    shared: gtk::Label,
    unchosen: gtk::Button,
    search: adw::PreferencesGroup,
    entry: gtk::SearchEntry,
    list: adw::PreferencesGroup,
    none: adw::ActionRow,
    rows: RefCell<Vec<FeatureRow>>,
    more: gtk::Button,
    /// How many rows there are at the most.
    most: Cell<usize>,
}

/// How many rows are drawn at once, and more each time the user asks.
const FEATURES: usize = 100;

impl FeatureList {
    fn new(app: &Rc<App>, key: &Key) -> FeatureList {
        let texts = &app.texts;
        let about = adw::PreferencesGroup::builder()
            .title(markup(&texts.get("Features_Title")))
            .description(markup(&texts.get("Features_Text")))
            .build();
        let unchosen = gtk::Button::builder()
            .label(texts.get("Features_RemoveUnchosen"))
            .halign(gtk::Align::Start)
            .margin_top(12)
            .build();
        about.add(&unchosen);
        let title = texts.get("Offline_Title");
        let offline = SwitchRow::new(app, key, &title, |instance, on| {
            instance.turn("offline", on)
        });
        about.add(&offline.row);
        let of_part = |title: &str| {
            let size = gtk::Label::new(None);
            size.add_css_class("dim-label");
            let row = adw::ActionRow::builder()
                .title(markup(&texts.get(title)))
                .build();
            row.add_suffix(&size);
            about.add(&row);
            size
        };
        let (always, shared) = (of_part("Features_Always"), of_part("Features_Shared"));
        let search = adw::PreferencesGroup::new();
        let words = texts.get("Features_Search");
        let entry = gtk::SearchEntry::builder().placeholder_text(&words).build();
        name(&entry, &words);
        search.add(&entry);
        let list = adw::PreferencesGroup::new();
        let none = adw::ActionRow::builder()
            .title(markup(&texts.get("Features_None")))
            .build();
        list.add(&none);
        let more = gtk::Button::builder()
            .label(texts.get("Features_More"))
            .halign(gtk::Align::Start)
            .margin_top(12)
            .build();
        list.add(&more);
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            unchosen.connect_clicked(move |button| {
                let Some(app) = weak.upgrade() else { return };
                let Some(instance) = now(&app, &key) else {
                    return;
                };
                change_by(&app, &key, button, instance.remove_unchosen());
            });
        }
        let look = |most: fn(usize) -> usize| {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            move || {
                let Some(app) = weak.upgrade() else { return };
                let instance = now(&app, &key);
                if let (Some(page), Some(instance)) = (app.open.borrow().as_ref(), instance) {
                    let own = &page.features;
                    own.most.set(most(own.most.get()));
                    own.show(&app, &key, instance.features.as_ref());
                };
            }
        };
        let (searched, asked) = (look(|_| FEATURES), look(|most| most + FEATURES));
        entry.connect_search_changed(move |_| searched());
        more.connect_clicked(move |_| asked());
        FeatureList {
            about,
            options: RefCell::default(),
            offline,
            always,
            shared,
            unchosen,
            search,
            entry,
            list,
            none,
            rows: RefCell::default(),
            more,
            most: Cell::new(FEATURES),
        }
    }

    fn show(&self, app: &Rc<App>, key: &Key, features: Option<&Features>) {
        for group in [&self.about, &self.search, &self.list] {
            group.set_visible(features.is_some());
        }
        let Some(features) = features else { return };
        show_options(
            app,
            key,
            &self.about,
            &mut self.options.borrow_mut(),
            &features.options,
        );
        self.offline.show(features.offline.on);
        let text = features.offline.text(&app.texts, size_text);
        self.offline.row.set_subtitle(&markup(&text));
        self.always.set_label(&glib::format_size(features.always));
        self.shared.set_label(&glib::format_size(features.shared));
        self.unchosen.set_visible(features.has_unchosen());
        let found = features.found(&self.entry.text());
        let shown = &found[..found.len().min(self.most.get())];
        let count = [shown.len().to_string(), found.len().to_string()];
        let count = app.texts.fill("Features_Count", &[&count[0], &count[1]]);
        self.search.set_description(Some(&markup(&count)));
        self.none
            .set_visible(found.is_empty() && !self.entry.text().is_empty());
        self.more.set_visible(shown.len() < found.len());
        let mut rows = self.rows.borrow_mut();
        // The rows stay while the features do, so that the keyboard's focus stays too.
        let names = rows.iter().map(|row| &row.name);
        if !names.eq(shown.iter().map(|one| &one.name)) {
            for row in rows.drain(..) {
                self.list.remove(&row.row);
            }
            for one in shown {
                let row = FeatureRow::new(app, key, &one.name);
                self.list.add(&row.row);
                rows.push(row);
            }
        }
        for (row, one) in rows.iter().zip(shown) {
            row.show(app, one);
        }
    }
}

struct FeatureRow {
    name: String,
    row: adw::ActionRow,
    size: gtk::Label,
    add: gtk::Button,
    remove: gtk::Button,
}

impl FeatureRow {
    fn new(app: &Rc<App>, key: &Key, feature: &str) -> FeatureRow {
        let row = adw::ActionRow::builder().title(markup(feature)).build();
        let size = gtk::Label::new(None);
        size.add_css_class("dim-label");
        row.add_suffix(&size);
        let button = |label: &str, adds: bool| {
            let label = app.texts.get(label);
            let button = gtk::Button::builder()
                .label(&label)
                .valign(gtk::Align::Center)
                .build();
            name(&button, &app.texts.fill("Item_Name", &[&label, feature]));
            let (weak, key, feature) = (Rc::downgrade(app), key.clone(), feature.to_owned());
            button.connect_clicked(move |button| {
                let Some(app) = weak.upgrade() else { return };
                if let Some(instance) = now(&app, &key) {
                    change_by(&app, &key, button, instance.feature(&feature, adds));
                }
            });
            row.add_suffix(&button);
            button
        };
        let (add, remove) = (button("Feature_Add", true), button("Feature_Remove", false));
        FeatureRow {
            name: feature.to_owned(),
            row,
            size,
            add,
            remove,
        }
    }

    fn show(&self, app: &App, feature: &Feature) {
        let texts = &app.texts;
        self.row.set_subtitle(&markup(&feature.text(texts, date)));
        let size = Some(feature.size).filter(|size| *size > 0);
        self.size
            .set_label(&size.map(glib::format_size).unwrap_or_default());
        self.add.set_visible(feature.offers_add());
        self.remove.set_visible(feature.offers_remove());
        let tip = |key: &str, size: u64| texts.fill(key, &[&glib::format_size(size)]);
        self.add
            .set_tooltip_text(Some(&tip("Feature_Comes", feature.comes)));
        self.remove
            .set_tooltip_text(Some(&tip("Feature_Frees", feature.frees)));
    }
}

fn size_text(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
}

/// Has a change made that may take a while: its button waits for it.
fn change_by(app: &Rc<App>, key: &Key, button: &gtk::Button, words: Vec<String>) {
    button.set_sensitive(false);
    let button = button.clone();
    app.change_then(key.0, words, move || button.set_sensitive(true));
}

/// A day such as `2026-12-27` as the user's locale writes it.
fn date(day: &str) -> String {
    let mut parts = day.split('-').map(str::parse::<i32>);
    let mut part = || parts.next()?.ok();
    let mut written = || {
        let (year, month, day) = (part()?, part()?, part()?);
        let day = glib::DateTime::from_utc(year, month, day, 0, 0, 0.0).ok()?;
        day.format("%x").ok()
    };
    written().map_or_else(|| day.to_owned(), |text| text.to_string())
}

/// A switch that asks for a change when the user turns it, and not when it shows one.
fn switch(label: &str, turned: impl Fn(bool) + 'static) -> (gtk::Switch, glib::SignalHandlerId) {
    let switch = gtk::Switch::builder().valign(gtk::Align::Center).build();
    name(&switch, label);
    let handler = switch.connect_active_notify(move |switch| turned(switch.is_active()));
    (switch, handler)
}

fn show_switch(switch: &gtk::Switch, handler: &glib::SignalHandlerId, on: bool) {
    switch.block_signal(handler);
    switch.set_active(on);
    switch.unblock_signal(handler);
}

/// Calls `done` once the user is done with what they typed: at Enter, or on leaving it.
fn when_typed(entry: &gtk::Entry, done: impl Fn() + 'static) {
    let done = Rc::new(done);
    {
        let done = done.clone();
        entry.connect_activate(move |_| done());
    }
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| done());
    entry.add_controller(focus);
}

/// The system as it is now, for a change that is asked of it.
fn now(app: &App, key: &Key) -> Option<Instance> {
    let all = app.instances();
    all.into_iter()
        .find(|(own, _)| own == key)
        .map(|(_, instance)| instance)
}

struct PortRow {
    row: adw::ActionRow,
    entry: gtk::Entry,
    switch: gtk::Switch,
    turned: glib::SignalHandlerId,
    shown: RefCell<Port>,
}

impl PortRow {
    fn new(app: &Rc<App>, key: &Key, port: &Port) -> Rc<PortRow> {
        let title = port.title(&app.texts);
        let host = app.texts.get("Port_Host");
        let entry = gtk::Entry::builder()
            .valign(gtk::Align::Center)
            .max_length(5)
            .width_chars(6)
            .max_width_chars(6)
            .input_purpose(gtk::InputPurpose::Digits)
            .tooltip_text(&host)
            .text(port.host_port.to_string())
            .build();
        name(&entry, &app.texts.fill("Item_Name", &[&host, &title]));
        let id = port.id();
        let (switch, turned) = {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            switch(&title, move |on| {
                let Some(app) = weak.upgrade() else { return };
                let Some(instance) = now(&app, &key) else {
                    return;
                };
                if let Some(port) = instance.ports.iter().find(|one| one.id() == id) {
                    app.change(key.0, instance.open(port, on));
                }
            })
        };
        let row = adw::ActionRow::builder().title(markup(&title)).build();
        row.add_suffix(&entry);
        row.add_suffix(&switch);
        let own = Rc::new(PortRow {
            row,
            entry,
            switch,
            turned,
            shown: RefCell::new(port.clone()),
        });
        let typed = {
            let (weak, own, key) = (Rc::downgrade(app), Rc::downgrade(&own), key.clone());
            move || {
                if let (Some(app), Some(own)) = (weak.upgrade(), own.upgrade()) {
                    own.typed(&app, &key);
                }
            }
        };
        when_typed(&own.entry, typed);
        own
    }

    fn typed(&self, app: &Rc<App>, key: &Key) {
        let Some(instance) = now(app, key) else {
            return;
        };
        // A row that goes away or cannot be changed any more loses the focus too.
        let port = self.shown.borrow().clone();
        let now = instance.ports.iter().find(|one| one.id() == port.id());
        if !now.is_some_and(|now| now.changeable) {
            return;
        }
        match instance.move_port(&port, &self.entry.text(), &app.texts) {
            Ok(None) => self.reset(),
            Ok(Some(words)) => app.change(key.0, words),
            Err(why) => app.refuse(&why),
        }
    }

    fn show(&self, app: &Rc<App>, port: &Port) {
        self.row.set_subtitle(&markup(&port.text(&app.texts)));
        self.entry.set_sensitive(port.changeable);
        self.switch.set_sensitive(port.changeable);
        let before = self.shown.replace(port.clone());
        // What is being typed stays while something else changes.
        if before.host_port != port.host_port {
            self.entry.set_text(&port.host_port.to_string());
        }
        show_switch(&self.switch, &self.turned, port.open);
    }

    fn reset(&self) {
        let (host_port, open) = {
            let shown = self.shown.borrow();
            (shown.host_port, shown.open)
        };
        self.entry.set_text(&host_port.to_string());
        show_switch(&self.switch, &self.turned, open);
    }
}

/// A setting that is a switch or a text.
enum OptionRow {
    Switch(Rc<SwitchRow>),
    Text(Rc<TextRow>),
}

impl OptionRow {
    fn new(app: &Rc<App>, key: &Key, setting: &Setting) -> OptionRow {
        let title = setting.title(&app.texts);
        if !setting.switch {
            return OptionRow::Text(TextRow::new(app, key, &title, setting));
        }
        let name = setting.name.clone();
        let row = SwitchRow::new(app, key, &title, move |instance, on| {
            instance.turn(&name, on)
        });
        OptionRow::Switch(row)
    }

    fn widget(&self) -> &adw::ActionRow {
        match self {
            OptionRow::Switch(row) => &row.row,
            OptionRow::Text(row) => &row.row,
        }
    }

    fn show(&self, setting: &Setting) {
        match self {
            OptionRow::Switch(row) => row.show(setting.value == "on"),
            OptionRow::Text(row) => {
                row.offer(setting);
                let before = row.shown.replace(setting.clone());
                // What is being typed stays while something else changes.
                if before.value != setting.value {
                    row.entry.set_text(&setting.value);
                }
            }
        }
    }

    fn reset(&self) {
        match self {
            OptionRow::Switch(row) => row.show(row.on.get()),
            OptionRow::Text(row) => row.reset(),
        }
    }
}

struct TextRow {
    row: adw::ActionRow,
    entry: gtk::Entry,
    /// Opens the terminal that asks for the default user, while there is none.
    set_up: gtk::Button,
    /// Says that there is none.
    none: String,
    shown: RefCell<Setting>,
}

impl TextRow {
    fn new(app: &Rc<App>, key: &Key, title: &str, setting: &Setting) -> Rc<TextRow> {
        let entry = gtk::Entry::builder()
            .valign(gtk::Align::Center)
            .width_chars(16)
            .text(&setting.value)
            .build();
        name(&entry, title);
        let row = adw::ActionRow::builder().title(markup(title)).build();
        let label = app.texts.get("User_SetUp");
        let set_up = gtk::Button::builder()
            .label(&label)
            .valign(gtk::Align::Center)
            .build();
        name(&set_up, &app.texts.fill("Item_Name", &[&label, title]));
        row.add_suffix(&set_up);
        row.add_suffix(&entry);
        {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            set_up.connect_clicked(move |_| {
                if let Some(app) = weak.upgrade() {
                    if let Some(instance) = now(&app, &key) {
                        app.change(key.0, instance.set_up_user());
                    }
                }
            });
        }
        let own = Rc::new(TextRow {
            row,
            entry,
            set_up,
            none: markup(&app.texts.get("User_None")),
            shown: RefCell::new(setting.clone()),
        });
        own.offer(setting);
        let typed = {
            let (weak, own, key) = (Rc::downgrade(app), Rc::downgrade(&own), key.clone());
            move || {
                if let (Some(app), Some(own)) = (weak.upgrade(), own.upgrade()) {
                    own.typed(&app, &key);
                }
            }
        };
        when_typed(&own.entry, typed);
        own
    }

    fn offer(&self, setting: &Setting) {
        let none = setting.needs_user();
        self.set_up.set_visible(none);
        self.row.set_subtitle(if none { &self.none } else { "" });
    }

    fn typed(&self, app: &Rc<App>, key: &Key) {
        let Some(instance) = now(app, key) else {
            return;
        };
        let words = instance.set(&self.shown.borrow(), &self.entry.text());
        match words {
            Some(words) => app.change(key.0, words),
            None => self.reset(),
        }
    }

    fn reset(&self) {
        let value = self.shown.borrow().value.clone();
        self.entry.set_text(&value);
    }
}

struct SwitchRow {
    row: adw::ActionRow,
    switch: gtk::Switch,
    turned: glib::SignalHandlerId,
    on: Cell<bool>,
}

impl SwitchRow {
    /// A switch by which the system is asked for the change that `words` says.
    fn new(
        app: &Rc<App>,
        key: &Key,
        title: &str,
        words: impl Fn(&Instance, bool) -> Vec<String> + 'static,
    ) -> Rc<SwitchRow> {
        let (switch, turned) = {
            let (weak, key) = (Rc::downgrade(app), key.clone());
            switch(title, move |on| {
                if let Some(app) = weak.upgrade() {
                    if let Some(instance) = now(&app, &key) {
                        app.change(key.0, words(&instance, on));
                    }
                }
            })
        };
        let row = adw::ActionRow::builder().title(markup(title)).build();
        row.add_suffix(&switch);
        row.set_activatable_widget(Some(&switch));
        Rc::new(SwitchRow {
            row,
            switch,
            turned,
            on: Cell::new(false),
        })
    }

    fn show(&self, on: bool) {
        self.on.set(on);
        show_switch(&self.switch, &self.turned, on);
    }
}

fn folder_row(app: &Rc<App>, key: &Key, path: &str) -> adw::ActionRow {
    let remove = gtk::Button::from_icon_name("user-trash-symbolic");
    remove.add_css_class("flat");
    remove.set_valign(gtk::Align::Center);
    let label = app.texts.get("Folder_Remove");
    remove.set_tooltip_text(Some(&label));
    name(&remove, &app.texts.fill("Item_Name", &[&label, path]));
    let row = adw::ActionRow::builder().title(markup(path)).build();
    row.add_suffix(&remove);
    let (weak, key, path) = (Rc::downgrade(app), key.clone(), path.to_owned());
    remove.connect_clicked(move |_| {
        if let Some(app) = weak.upgrade() {
            if let Some(instance) = now(&app, &key) {
                app.change(key.0, instance.share(&path, false));
            }
        }
    });
    row
}

fn add_folder(app: &Rc<App>, key: &Key) {
    let (weak, key) = (Rc::downgrade(app), key.clone());
    pick_folder(&app.window, &app.texts.get("Folder_Add"), move |folder| {
        let Some(app) = weak.upgrade() else { return };
        if let Some(instance) = now(&app, &key) {
            app.change(key.0, instance.share(&folder, true));
        }
    });
}
