//! The first settings of something, step by step: the last step sums up what was chosen, and then all of it
//! is done, one thing after the other. It opens once by itself, can be left at any time, and is opened again
//! from the settings. Each step asks for something that can be set in the settings as well, and nothing is
//! there that cannot be done.

use crate::report::{Desktop, Instance, Offered};
use crate::subsystem::KernelKind;
use crate::texts::Texts;

/// Something that is chosen or not.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    pub title: String,
    pub text: String,
    pub recommended: bool,
    pub chosen: bool,
    /// The user is asked for a folder when it is chosen, which is this one then.
    pub takes_folder: bool,
    pub folder: Option<String>,
}

/// Something that is typed. What is typed as a secret is shown nowhere.
#[derive(Clone, Default)]
pub struct Field {
    pub title: String,
    pub secret: bool,
    pub value: String,
}

/// A step of a guide: what it is about, and what is chosen or typed there.
#[derive(Clone, Default)]
pub struct Step {
    pub title: String,
    pub text: String,
    /// Something to know before anything is answered.
    pub note: String,
    /// Boxes that stand for things, row by row. Those of the next row reach over all of these.
    pub picture: Vec<Vec<String>>,
    /// One of the choices is chosen, and not any number of them.
    pub single: bool,
    pub choices: Vec<Choice>,
    pub fields: Vec<Field>,
}

impl Step {
    fn new(texts: &Texts, title: &str, text: &str) -> Step {
        Step {
            title: texts.get(title),
            text: texts.get(text),
            ..Step::default()
        }
    }

    pub fn has_answer(&self) -> bool {
        !self.choices.is_empty() || !self.fields.is_empty()
    }

    /// What was chosen here, in a line.
    pub fn answer(&self, texts: &Texts) -> String {
        let chosen = self.choices.iter().filter(|one| one.chosen);
        let chosen = chosen.map(|one| one.folder.clone().unwrap_or_else(|| one.title.clone()));
        let typed = self.fields.iter().filter(|one| !one.secret);
        let typed = typed.map(|one| one.value.trim().to_owned());
        let all: Vec<_> = chosen.chain(typed).collect();
        match all.is_empty() {
            true => texts.get("Guide_None"),
            false => all.join(", "),
        }
    }

    /// Which of the choices of a step with one is chosen.
    fn only(&self) -> usize {
        self.choices.iter().position(|one| one.chosen).unwrap_or(0)
    }
}

/// What a task has done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// These words of the subsystem's program, one after the other, with a line that is none of the words. The
    /// first of them may fail when `tries`.
    Words {
        all: Vec<Vec<String>>,
        line: Option<String>,
        tries: bool,
    },
    /// Installs a system, in a folder of its own in this one or where systems are kept.
    Install { id: String, folder: Option<String> },
    /// Opens the page that has the installers.
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    Waiting,
    /// With what it says of how far it is.
    Working(String),
    Done,
    Failed(String),
}

/// Something that is done once all was chosen.
#[derive(Debug, Clone)]
pub struct Task {
    pub title: String,
    pub job: Job,
    /// The first task has to be done before.
    pub needs_first: bool,
    pub progress: Progress,
}

impl Task {
    fn new(title: String, job: Job) -> Task {
        Task {
            title,
            job,
            needs_first: false,
            progress: Progress::Waiting,
        }
    }

    pub fn text(&self, texts: &Texts) -> String {
        match &self.progress {
            Progress::Waiting => texts.get("Guide_Waiting"),
            Progress::Working(detail) if detail.is_empty() => texts.get("Guide_Working"),
            Progress::Working(detail) => detail.clone(),
            Progress::Done => texts.get("Guide_Done"),
            Progress::Failed(why) => texts.fill("Notice", &[&texts.get("Guide_Failed"), why]),
        }
    }
}

/// What is asked about one system, and where its steps begin: its user, its desktops, what it sees of this
/// computer, and how its features come.
struct Asked {
    first: Instance,
    in_pieces: bool,
    from: usize,
    desktops: Vec<Desktop>,
}

/// How many steps that is.
const QUESTIONS: usize = 4;

enum About {
    /// DSX itself: which systems to have. The kinds are those of the choices after DSL.
    Dsx(Vec<&'static KernelKind>),
    /// A system of DSL, or one of those that can be installed.
    System {
        asked: Vec<Asked>,
        /// The first step asks which one it is to be, and it is installed in this folder.
        new: Option<Option<String>>,
    },
}

pub struct Guide {
    pub title: String,
    finish: String,
    all: Vec<Step>,
    about: About,
    at: usize,
    furthest: usize,
    pub tasks: Vec<Task>,
    /// What was chosen is being done, or was.
    pub begun: bool,
    pub working: bool,
}

/// The steps of DSX's guide that others ask about.
const CHOOSE: usize = 2;
const PLACE: usize = 3;

impl Guide {
    fn new(title: String, finish: String, all: Vec<Step>, about: About) -> Guide {
        let mut guide = Guide {
            title,
            finish,
            all,
            about,
            at: 0,
            furthest: 0,
            tasks: Vec::new(),
            begun: false,
            working: false,
        };
        guide.at = guide.needed().first().copied().unwrap_or(0);
        guide.furthest = guide.at;
        guide
    }

    /// What DSX is and which systems to have, of DSL and of the `kernels` that have an installer for this
    /// computer. DSL's own guide follows when it was chosen, since which Linux it is and so what is downloaded
    /// is only known there: nothing is kept of a choice that was not made to its end.
    pub fn of_dsx(texts: &Texts, kernels: Vec<&'static KernelKind>) -> Guide {
        let boxed = |name: &str, key: &str| format!("{name}\n{}", texts.get(key));
        let mut about = Step::new(texts, "Dsx_Title", "Dsx_Text");
        about.picture = vec![vec![
            boxed("DSL", "Dsx_dsl"),
            boxed("DSW", "Dsx_dsw"),
            boxed("DSG", "Dsx_dsg"),
        ]];
        let mut systems = Step::new(texts, "Systems_Title", "Systems_Text");
        systems.picture = vec![
            vec![
                "GNOME".to_owned(),
                "KDE Plasma".to_owned(),
                boxed("Android", "Systems_Android"),
            ],
            vec![texts.get("Systems_Shared")],
            vec![texts.get("Systems_Own")],
        ];
        let mut choose = Step::new(texts, "Choose_Title", "Choose_Text");
        choose.choices.push(Choice {
            title: "DSL".to_owned(),
            text: texts.get("About_dsl"),
            recommended: true,
            chosen: true,
            ..Choice::default()
        });
        choose.choices.extend(kernels.iter().map(|kind| Choice {
            title: kind.name.to_owned(),
            text: texts.get(&format!("About_{}", kind.tag)),
            ..Choice::default()
        }));
        let mut place = Step::new(texts, "Place_Title", "Place_Text");
        place.single = true;
        place.choices = vec![
            Choice {
                title: texts.get("Place_Default"),
                text: texts.get("Place_DefaultText"),
                recommended: true,
                chosen: true,
                ..Choice::default()
            },
            Choice {
                title: texts.get("Place_Other"),
                text: texts.get("Place_OtherText"),
                takes_folder: true,
                ..Choice::default()
            },
        ];
        let last = Step::new(texts, "Guide_Check", "Check_Dsx");
        Guide::new(
            texts.fill("Guide_Title", &["DSX"]),
            texts.get("Guide_Go"),
            vec![about, systems, choose, place, last],
            About::Dsx(kernels),
        )
    }

    /// A new system of DSL, in a folder of its own in `folder` or where systems are kept. Which one it is, is
    /// the first thing that is asked. `size` writes a number of bytes. None when there is none to install.
    pub fn of_new(
        texts: &Texts,
        offers: &[Offered],
        suggested: &str,
        folder: Option<String>,
        size: impl Fn(u64) -> String,
    ) -> Option<Guide> {
        let default = offers.iter().position(|one| one.default).unwrap_or(0);
        let mut system = Step::new(texts, "Os_Title", "Os_Text");
        system.single = true;
        system.note = note_of(texts, &offers.first()?.first);
        system.choices = (offers.iter().enumerate())
            .map(|(at, offer)| Choice {
                title: offer.name.clone(),
                text: texts.fill("Install_Size", &[&size(offer.download)]),
                recommended: offer.default,
                chosen: at == default,
                ..Choice::default()
            })
            .collect();
        let mut all = vec![system];
        let mut asked = Vec::new();
        // Each system has questions of its own.
        for offer in offers {
            asked.push(ask(
                texts,
                &offer.first,
                offer.in_pieces,
                suggested,
                &mut all,
            ));
        }
        all.push(Step::new(texts, "Guide_Check", "Check_Dsl"));
        let new = Some(folder);
        Some(Guide::new(
            texts.fill("Guide_Title", &["DSL"]),
            texts.get("Start"),
            all,
            About::System { asked, new },
        ))
    }

    /// A system of DSL that is installed. A user who is there already is not asked for again.
    pub fn of_instance(texts: &Texts, instance: &Instance, suggested: &str) -> Guide {
        let mut all = Vec::new();
        let in_pieces = instance.features.is_some();
        let asked = vec![ask(texts, instance, in_pieces, suggested, &mut all)];
        all.push(Step::new(texts, "Guide_Check", "Check_Dsl"));
        let mut guide = Guide::new(
            texts.fill("Guide_Title", &[&instance.name]),
            texts.get("Start"),
            all,
            About::System { asked, new: None },
        );
        let first = guide.at;
        guide.all[first].note = note_of(texts, instance);
        guide
    }

    /// Whether what was chosen before leaves anything to be asked in a step.
    fn is_needed(&self, step: usize) -> bool {
        match &self.about {
            About::Dsx(_) => step != PLACE || self.has_dsl(),
            About::System { asked, .. } => {
                let its =
                    (asked.iter()).find(|one| (one.from..one.from + QUESTIONS).contains(&step));
                let Some(its) = its else { return true };
                its.from == self.system(asked).from
                    && match step - its.from {
                        0 => needs_user(&its.first),
                        1 => !its.desktops.is_empty(),
                        2 => !its.first.shares.is_empty(),
                        _ => its.in_pieces,
                    }
            }
        }
    }

    fn has_dsl(&self) -> bool {
        self.all[CHOOSE].choices[0].chosen
    }

    /// The system that is asked about: the chosen one of those that can be installed.
    fn system<'a>(&self, asked: &'a [Asked]) -> &'a Asked {
        match asked {
            [only] => only,
            asked => &asked[self.all[0].only()],
        }
    }

    /// The steps there are for what was chosen so far, by their places among all.
    pub fn needed(&self) -> Vec<usize> {
        (0..self.all.len())
            .filter(|step| self.is_needed(*step))
            .collect()
    }

    pub fn step(&self, at: usize) -> &Step {
        &self.all[at]
    }

    pub fn at(&self) -> usize {
        self.at
    }

    pub fn current(&self) -> &Step {
        &self.all[self.at]
    }

    pub fn is_last(&self) -> bool {
        self.at + 1 == self.all.len()
    }

    pub fn is_done(&self) -> bool {
        self.begun && !self.working && self.tasks.iter().all(|one| one.progress == Progress::Done)
    }

    pub fn has_failed(&self) -> bool {
        self.begun && !self.working && !self.is_done()
    }

    pub fn can_go_back(&self) -> bool {
        !self.begun && self.needed().first() != Some(&self.at)
    }

    pub fn has_next(&self) -> bool {
        !self.begun || self.has_failed()
    }

    pub fn next_text(&self, texts: &Texts) -> String {
        match (self.has_failed(), self.is_last()) {
            (true, _) => texts.get("Guide_Retry"),
            (_, true) => self.finish.clone(),
            _ => texts.get("Guide_Next"),
        }
    }

    pub fn leave_text(&self, texts: &Texts) -> String {
        texts.get(if self.begun {
            "Guide_Close"
        } else {
            "Guide_Later"
        })
    }

    /// Whether a step was reached, and can be opened again.
    pub fn can_open(&self, step: usize) -> bool {
        !self.begun && step <= self.furthest && self.is_needed(step)
    }

    pub fn open(&mut self, step: usize) {
        if self.can_open(step) {
            self.at = step;
        }
    }

    pub fn back(&mut self) {
        let before = self.needed().into_iter().rfind(|step| *step < self.at);
        if let Some(before) = before.filter(|_| !self.begun) {
            self.at = before;
        }
    }

    /// Goes to the next step, or has the tasks be there after the last one: whether it did that. An error
    /// says why the step cannot be left as it is.
    pub fn next(&mut self, texts: &Texts) -> Result<bool, String> {
        self.check(texts)?;
        let next = self.needed().into_iter().find(|step| *step > self.at);
        if let Some(next) = next {
            self.at = next;
            self.furthest = self.furthest.max(next);
            return Ok(false);
        }
        self.tasks = self.make_tasks(texts);
        self.begun = true;
        Ok(true)
    }

    pub fn choose(&mut self, choice: usize, on: bool) {
        let step = &mut self.all[self.at];
        if step.single {
            for (at, one) in step.choices.iter_mut().enumerate() {
                one.chosen = at == choice;
            }
        } else {
            step.choices[choice].chosen = on;
        }
    }

    pub fn take_folder(&mut self, choice: usize, folder: String) {
        self.all[self.at].choices[choice].folder = Some(folder);
    }

    pub fn typed(&mut self, field: usize, value: String) {
        self.all[self.at].fields[field].value = value;
    }

    /// What was chosen in each step before the last one.
    pub fn summary(&self, texts: &Texts) -> Vec<(String, String)> {
        let steps = self.needed().into_iter().map(|step| &self.all[step]);
        let answered = steps.filter(|step| step.has_answer());
        answered
            .map(|step| (step.title.clone(), step.answer(texts)))
            .collect()
    }

    fn check(&self, texts: &Texts) -> Result<(), String> {
        let refuse = |key: &str| Err(texts.get(key));
        match &self.about {
            About::Dsx(_) if self.at == CHOOSE => {
                match self.current().choices.iter().any(|one| one.chosen) {
                    true => Ok(()),
                    false => refuse("Choose_Nothing"),
                }
            }
            About::Dsx(_) if self.at == PLACE => {
                let other = &self.current().choices[1];
                match other.chosen && other.folder.is_none() {
                    true => refuse("Place_Nothing"),
                    false => Ok(()),
                }
            }
            About::System { asked, .. } if self.at == self.system(asked).from => {
                match &self.current().fields[..] {
                    [name, ..] if !is_new_name(name.value.trim()) => refuse("User_BadName"),
                    [_, password, _] if password.value.is_empty() => refuse("User_BadPassword"),
                    [_, password, again] if password.value != again.value => refuse("User_Differs"),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }

    /// Whether DSL's own guide follows, and the folder that was named for its systems.
    pub fn following(&self) -> Option<Option<String>> {
        let About::Dsx(_) = self.about else {
            return None;
        };
        let other = &self.all[PLACE].choices[1];
        let folder = other.folder.clone().filter(|_| other.chosen);
        self.has_dsl().then_some(folder)
    }

    /// Whether it is DSX's own.
    pub fn is_of_dsx(&self) -> bool {
        matches!(self.about, About::Dsx(_))
    }

    /// The id of the installed system it is about.
    pub fn instance(&self) -> Option<&str> {
        match &self.about {
            About::System { asked, new: None } => asked.first().map(|one| one.first.id.as_str()),
            _ => None,
        }
    }

    fn make_tasks(&self, texts: &Texts) -> Vec<Task> {
        match &self.about {
            About::Dsx(kernels) => {
                let chosen = self.all[CHOOSE].choices[1..].iter().zip(kernels);
                chosen
                    .filter(|(choice, _)| choice.chosen)
                    .map(|(_, kind)| Task::new(texts.fill("Task_Page", &[kind.name]), Job::Page))
                    .collect()
            }
            About::System { asked, new } => {
                let its = self.system(asked);
                let mut tasks = self.tasks_of(texts, its, new.is_some());
                if let Some(folder) = new {
                    let install = Job::Install {
                        id: its.first.id.clone(),
                        folder: folder.clone(),
                    };
                    for task in &mut tasks {
                        task.needs_first = true;
                    }
                    let title = texts.fill("Task_Install", &[&its.first.name]);
                    tasks.insert(0, Task::new(title, install));
                }
                tasks
            }
        }
    }

    /// What was chosen, as what the system's program is to do. What a start reads is before the first one that
    /// starts it.
    fn tasks_of(&self, texts: &Texts, its: &Asked, new: bool) -> Vec<Task> {
        let first = &its.first;
        let step = |question: usize| &self.all[its.from + question];
        let say = |all: Vec<Vec<String>>, line: Option<String>| Job::Words {
            all,
            line,
            tries: false,
        };
        let mut tasks = Vec::new();
        let shares = first.shares.iter().zip(&step(2).choices);
        let changed: Vec<_> = shares
            .filter(|(share, choice)| share.on != choice.chosen)
            .map(|(share, choice)| first.share(&share.name, choice.chosen))
            .collect();
        if !changed.is_empty() {
            tasks.push(Task::new(texts.get("Pc_Title"), say(changed, None)));
        }
        if needs_user(first) {
            let [name, password, _] = &step(0).fields[..] else {
                unreachable!("a user has a name and a password")
            };
            let name = name.value.trim();
            let mut words = first.set_up_user();
            words.push(name.to_owned());
            let job = say(vec![words], Some(password.value.clone()));
            tasks.push(Task::new(texts.fill("Task_User", &[name]), job));
        }
        // The first choice is to have none.
        if let Some(desktop) = (step(1).only().checked_sub(1)).and_then(|at| its.desktops.get(at)) {
            let job = say(vec![first.desktop(&desktop.id, true)], None);
            tasks.push(Task::new(texts.fill("Task_Desktop", &[&desktop.name]), job));
        }
        let whole = step(3).choices[1].chosen;
        if whole != is_whole(first) {
            let title = if whole { "Bring_All" } else { "Bring_Use" };
            let job = say(vec![first.turn("offline", whole)], None);
            tasks.push(Task::new(texts.get(title), job));
        }
        let mut all = vec![first.simply("open-terminal")];
        if new {
            // It was gone through before the system was there. Should this fail, it is offered once more.
            all.insert(0, first.simply("guided"));
        }
        let job = Job::Words {
            all,
            line: None,
            tries: new,
        };
        tasks.push(Task::new(texts.get("Task_Terminal"), job));
        tasks
    }
}

/// Puts the steps about a system behind `all`.
fn ask(
    texts: &Texts,
    first: &Instance,
    in_pieces: bool,
    suggested: &str,
    all: &mut Vec<Step>,
) -> Asked {
    let from = all.len();
    let field = |title: &str, secret: bool, value: &str| Field {
        title: texts.get(title),
        secret,
        value: value.to_owned(),
    };
    let mut user = Step::new(texts, "Page_User", "User_GuideText");
    user.fields = vec![
        field("User_Name", false, suggested),
        field("User_Password", true, ""),
        field("User_PasswordAgain", true, ""),
    ];
    let desktops = first.desktops.iter().filter(|one| !one.added);
    let desktops: Vec<_> = desktops.cloned().collect();
    let mut desk = Step::new(texts, "Desktops_Title", "Desk_Text");
    desk.single = true;
    desk.choices.push(Choice {
        title: texts.get("Desk_None"),
        text: texts.get("Desk_NoneText"),
        recommended: true,
        chosen: true,
        ..Choice::default()
    });
    desk.choices.extend(desktops.iter().map(|one| Choice {
        title: one.name.clone(),
        text: one.about(texts),
        ..Choice::default()
    }));
    // As the system's program says it begins: all of it, and of a sandbox nothing.
    let mut computer = Step::new(texts, "Pc_Title", "Pc_FoldersText");
    computer.choices = (first.shares.iter())
        .map(|share| Choice {
            title: texts.get(&format!("Share_{}", share.name)),
            chosen: share.on,
            ..Choice::default()
        })
        .collect();
    let mut bring = Step::new(texts, "Bring_Title", "Bring_Text");
    bring.single = true;
    bring.choices = vec![
        Choice {
            title: texts.get("Bring_Use"),
            text: texts.get("Bring_UseText"),
            recommended: true,
            chosen: !is_whole(first),
            ..Choice::default()
        },
        Choice {
            title: texts.get("Bring_All"),
            text: texts.get("Bring_AllText"),
            chosen: is_whole(first),
            ..Choice::default()
        },
    ];
    all.extend([user, desk, computer, bring]);
    Asked {
        first: first.clone(),
        in_pieces,
        from,
        desktops,
    }
}

/// That a system is a sandbox. Its own program says so, as it says what a sandbox begins with: which systems
/// are, and what of the computer they see at first, is written there alone.
fn note_of(texts: &Texts, system: &Instance) -> String {
    match system.sandbox {
        true => texts.get("Sandbox_Text"),
        false => String::new(),
    }
}

fn needs_user(first: &Instance) -> bool {
    first.options.iter().any(|one| one.needs_user())
}

fn is_whole(first: &Instance) -> bool {
    first.features.as_ref().is_some_and(|one| one.offline.on)
}

/// Whether every distribution takes the name for a new user.
fn is_new_name(name: &str) -> bool {
    let starts = |c: char| c.is_ascii_lowercase() || c == '_';
    name.len() <= 32
        && name.starts_with(starts)
        && (name.chars()).all(|c| starts(c) || c.is_ascii_digit() || c == '-')
}
