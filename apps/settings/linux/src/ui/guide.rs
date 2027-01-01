//! The window of the first settings: the steps on the left, the open one beside them, and the buttons below.
//! Closing it leaves what is being done to go on.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::{gio, glib};

use super::{announce, name, open_releases, pick_folder, App};
use crate::guide::{Guide, Job, Progress};
use crate::texts::markup;

pub struct GuideWindow {
    app: Weak<App>,
    window: adw::Window,
    guide: RefCell<Guide>,
    steps: gtk::Box,
    page: gtk::Box,
    scroll: gtk::ScrolledWindow,
    problem: gtk::Label,
    leave: gtk::Button,
    back: gtk::Button,
    next: gtk::Button,
    /// The rows of what is being done, as they are drawn.
    tasks: RefCell<Vec<(adw::ActionRow, gtk::Spinner)>>,
}

fn words(text: &str, class: &str) -> gtk::Label {
    let label = gtk::Label::builder()
        .use_markup(true)
        .label(markup(text))
        .xalign(0.0)
        .wrap(true)
        .build();
    if !class.is_empty() {
        label.add_css_class(class);
    }
    label
}

impl GuideWindow {
    pub fn new(app: &Rc<App>, guide: Guide) -> Rc<GuideWindow> {
        let texts = &app.texts;
        let window = adw::Window::builder()
            .transient_for(&app.window)
            .modal(true)
            .default_width(760)
            .default_height(560)
            .width_request(360)
            .height_request(360)
            .build();
        let steps = gtk::Box::new(gtk::Orientation::Vertical, 2);
        steps.set_width_request(200);
        steps.set_margin_start(12);
        steps.set_margin_end(12);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.set_margin_start(12);
        page.set_margin_end(24);
        page.set_margin_bottom(12);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .hexpand(true)
            .vexpand(true)
            .child(&page)
            .build();
        let both = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        both.append(&steps);
        both.append(&gtk::Separator::new(gtk::Orientation::Vertical));
        both.append(&scroll);
        let problem = words("", "error");
        problem.set_hexpand(true);
        let (leave, back, next) = (gtk::Button::new(), gtk::Button::new(), gtk::Button::new());
        back.set_label(&texts.get("Guide_Back"));
        next.add_css_class("suggested-action");
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        for side in [
            gtk::Box::set_margin_start,
            gtk::Box::set_margin_end,
            gtk::Box::set_margin_top,
            gtk::Box::set_margin_bottom,
        ] {
            side(&buttons, 12);
        }
        buttons.append(&leave);
        buttons.append(&problem);
        buttons.append(&back);
        buttons.append(&next);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&both));
        view.add_bottom_bar(&buttons);
        window.set_content(Some(&view));
        window.set_default_widget(Some(&next));
        let own = Rc::new(GuideWindow {
            app: Rc::downgrade(app),
            window,
            guide: RefCell::new(guide),
            steps,
            page,
            scroll,
            problem,
            leave,
            back,
            next,
            tasks: RefCell::default(),
        });
        let weak = Rc::downgrade(&own);
        own.leave.connect_clicked(move |_| {
            if let Some(own) = weak.upgrade() {
                own.window.close();
            }
        });
        let weak = Rc::downgrade(&own);
        own.back.connect_clicked(move |_| {
            if let Some(own) = weak.upgrade() {
                own.guide.borrow_mut().back();
                own.draw();
            }
        });
        let weak = Rc::downgrade(&own);
        own.next.connect_clicked(move |_| {
            if let Some(own) = weak.upgrade() {
                own.go_on();
            }
        });
        let weak = Rc::downgrade(&own);
        own.window.connect_close_request(move |_| {
            if let (Some(own), Some(app)) = (weak.upgrade(), own_app(&weak)) {
                app.guide.replace(None);
                own.keep(&app);
            }
            glib::Propagation::Proceed
        });
        own.draw();
        own
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Has it not open by itself again, now that the user left it or went through it.
    fn keep(&self, app: &Rc<App>) {
        let guide = self.guide.borrow();
        if guide.is_of_dsx() || guide.instance().is_some() {
            app.keep_guided(guide.instance());
        }
    }

    /// Something of what is being done changed.
    pub fn told(&self, app: &App) {
        let guide = self.guide.borrow();
        let rows = self.tasks.borrow();
        for (task, (row, spinner)) in guide.tasks.iter().zip(rows.iter()) {
            let works = matches!(task.progress, Progress::Working(_));
            let text = match (&task.job, works) {
                (Job::Install { id, .. }, true) => app.install_text(id),
                _ => None,
            };
            let text = text.unwrap_or_else(|| task.text(&app.texts));
            row.set_subtitle(&markup(&text));
            spinner.set_visible(works);
            spinner.set_spinning(works);
        }
    }

    fn draw(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let texts = &app.texts;
        let guide = self.guide.borrow();
        self.window.set_title(Some(&guide.title));
        self.problem.set_label("");
        self.leave.set_label(&guide.leave_text(texts));
        self.back.set_visible(guide.can_go_back());
        self.next.set_visible(guide.has_next());
        self.next.set_label(&guide.next_text(texts));
        self.draw_steps(&guide);
        while let Some(child) = self.page.first_child() {
            self.page.remove(&child);
        }
        self.tasks.borrow_mut().clear();
        self.scroll.vadjustment().set_value(0.0);
        let step = guide.current();
        self.page.append(&words(&step.title, "title-2"));
        if guide.begun {
            let group = adw::PreferencesGroup::new();
            for task in &guide.tasks {
                let row = adw::ActionRow::builder().title(markup(&task.title)).build();
                let spinner = gtk::Spinner::new();
                row.add_suffix(&spinner);
                group.add(&row);
                self.tasks.borrow_mut().push((row, spinner));
            }
            self.page.append(&group);
            drop(guide);
            self.told(&app);
            return;
        }
        self.page.append(&words(&step.text, ""));
        if !step.note.is_empty() {
            self.page.append(&words(&step.note, "heading"));
        }
        for row in &step.picture {
            let boxes = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            boxes.set_homogeneous(true);
            for text in row {
                let label = words(text, "card");
                label.set_justify(gtk::Justification::Center);
                label.set_xalign(0.5);
                // The card has no space of its own around its text.
                label.set_height_request(56);
                boxes.append(&label);
            }
            self.page.append(&boxes);
        }
        self.draw_choices(&guide);
        for (at, field) in step.fields.iter().enumerate() {
            self.page.append(&words(&field.title, "heading"));
            let typed = {
                let weak = Rc::downgrade(self);
                move |text: String| {
                    if let Some(own) = weak.upgrade() {
                        own.guide.borrow_mut().typed(at, text);
                    }
                }
            };
            let entry: gtk::Widget = if field.secret {
                let entry = gtk::PasswordEntry::builder().show_peek_icon(true).build();
                entry.set_text(&field.value);
                entry.connect_changed(move |entry| typed(entry.text().to_string()));
                entry.upcast()
            } else {
                let entry = gtk::Entry::builder().text(&field.value).build();
                entry.connect_changed(move |entry| typed(entry.text().to_string()));
                entry.upcast()
            };
            entry.set_halign(gtk::Align::Start);
            entry.set_width_request(280);
            entry.update_property(&[gtk::accessible::Property::Label(&field.title)]);
            self.page.append(&entry);
        }
        if guide.is_last() {
            let group = adw::PreferencesGroup::new();
            for (title, value) in guide.summary(texts) {
                let row = adw::ActionRow::builder()
                    .title(markup(&title))
                    .subtitle(markup(&value))
                    .build();
                group.add(&row);
            }
            self.page.append(&group);
        }
        // The page changed under whoever does not see it.
        announce(
            &self.window,
            &texts.fill("Notice", &[&step.title, &step.text]),
        );
    }

    fn draw_steps(self: &Rc<Self>, guide: &Guide) {
        while let Some(child) = self.steps.first_child() {
            self.steps.remove(&child);
        }
        for step in guide.needed() {
            let label = gtk::Label::builder()
                .label(&guide.step(step).title)
                .xalign(0.0)
                .wrap(true)
                .build();
            let button = gtk::Button::builder().child(&label).build();
            if step != guide.at() {
                button.add_css_class("flat");
            }
            button.set_sensitive(guide.can_open(step));
            name(&button, &guide.step(step).title);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(own) = weak.upgrade() {
                    own.guide.borrow_mut().open(step);
                    own.draw();
                }
            });
            self.steps.append(&button);
        }
    }

    fn draw_choices(self: &Rc<Self>, guide: &Guide) {
        let step = guide.current();
        if step.choices.is_empty() {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let group = adw::PreferencesGroup::new();
        let mut first: Option<gtk::CheckButton> = None;
        for (at, choice) in step.choices.iter().enumerate() {
            let check = gtk::CheckButton::new();
            check.set_valign(gtk::Align::Center);
            if step.single {
                check.set_group(first.as_ref());
                first.get_or_insert_with(|| check.clone());
            }
            check.set_active(choice.chosen);
            name(&check, &choice.title);
            let text = match &choice.folder {
                Some(folder) => format!("{}\n{folder}", choice.text),
                None => choice.text.clone(),
            };
            let row = adw::ActionRow::builder()
                .title(markup(&choice.title))
                .subtitle(markup(&text))
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            if choice.recommended {
                row.add_suffix(&words(&app.texts.get("Guide_Recommended"), "dim-label"));
            }
            let (weak, takes_folder, title) = (
                Rc::downgrade(self),
                choice.takes_folder,
                choice.title.clone(),
            );
            check.connect_toggled(move |check| {
                let Some(own) = weak.upgrade() else { return };
                let on = check.is_active();
                if step_is_single(&own) && !on {
                    // The one that is chosen now says so itself.
                    return;
                }
                own.guide.borrow_mut().choose(at, on);
                // What was chosen may take steps away or bring others.
                own.draw_steps(&own.guide.borrow());
                if takes_folder {
                    own.ask_folder(at, &title);
                }
            });
            group.add(&row);
        }
        self.page.append(&group);
    }

    fn ask_folder(self: &Rc<Self>, choice: usize, title: &str) {
        let weak = Rc::downgrade(self);
        pick_folder(&self.window, title, move |folder| {
            if let Some(own) = weak.upgrade() {
                own.guide.borrow_mut().take_folder(choice, folder);
                own.draw();
            }
        });
    }

    /// Goes to the next step, or does what was chosen, or what of it failed.
    fn go_on(self: &Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let begins = {
            let mut guide = self.guide.borrow_mut();
            if guide.working || guide.is_done() {
                return;
            }
            match guide.begun {
                true => Ok(true),
                false => guide.next(&app.texts),
            }
        };
        match begins {
            Err(why) => {
                self.problem.set_label(&markup(&why));
                announce(&self.window, &why);
            }
            Ok(false) => self.draw(),
            Ok(true) => {
                self.guide.borrow_mut().working = true;
                self.keep(&app);
                self.draw();
                // It goes on when the window is closed.
                let own = self.clone();
                glib::spawn_future_local(async move { own.work(&app).await });
            }
        }
    }

    async fn work(self: &Rc<Self>, app: &Rc<App>) {
        let count = self.guide.borrow().tasks.len();
        for at in 0..count {
            let job = {
                let mut guide = self.guide.borrow_mut();
                let waits =
                    guide.tasks[at].needs_first && guide.tasks[0].progress != Progress::Done;
                // It waits: the one that failed says why.
                if waits || guide.tasks[at].progress == Progress::Done {
                    continue;
                }
                guide.tasks[at].progress = Progress::Working(String::new());
                guide.tasks[at].job.clone()
            };
            self.told(app);
            let done = do_job(app, self.kind(app), job).await;
            self.guide.borrow_mut().tasks[at].progress = match done {
                Ok(()) => Progress::Done,
                Err(why) => Progress::Failed(why),
            };
            self.told(app);
        }
        self.guide.borrow_mut().working = false;
        let following = {
            let guide = self.guide.borrow();
            guide.is_done().then(|| guide.following()).flatten()
        };
        let next = following.and_then(|folder| app.new_system(folder));
        let is_open = self.window.is_visible();
        match next {
            Some(next) if is_open => {
                self.guide.replace(next);
                self.draw();
            }
            _ if count == 0 => self.window.close(),
            _ => self.draw(),
        }
    }

    /// The kind whose system it is about.
    fn kind(&self, app: &App) -> usize {
        app.offering().map_or(0, |(kind, _)| kind)
    }
}

fn own_app(own: &Weak<GuideWindow>) -> Option<Rc<App>> {
    own.upgrade()?.app.upgrade()
}

fn step_is_single(own: &GuideWindow) -> bool {
    own.guide.borrow().current().single
}

async fn do_job(app: &Rc<App>, kind: usize, job: Job) -> Result<(), String> {
    match job {
        Job::Page => open_releases(),
        Job::Install { id, folder } => {
            let offered = app.offering().and_then(|(_, report)| {
                let mut offered = report.offered.into_iter();
                offered.find(|one| one.id == id)
            });
            match offered {
                Some(offered) => app.install(kind, offered, folder).await,
                None => Err(app.texts.get("Install_Stopped")),
            }
        }
        Job::Words { all, line, tries } => {
            let program = app.sources.borrow()[kind].program.clone();
            let done = gio::spawn_blocking(move || {
                for (at, words) in all.iter().enumerate() {
                    let done = program.run_with(words, line.as_deref());
                    if !(tries && at == 0) {
                        done?;
                    }
                }
                Ok(())
            });
            done.await.unwrap_or_else(|_| Err(String::new()))
        }
    }
}
