//! A subsystem's version, and how the app has it updated.

use serde::Deserialize;

use crate::report::Report;
use crate::texts::Texts;

/// What `update --check --json` prints.
#[derive(Debug, Deserialize)]
struct Answer {
    newer: Option<String>,
    /// An update shuts something down, which may be another user's.
    #[serde(default)]
    stops: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Step {
    /// Nobody asked yet.
    #[default]
    Unasked,
    Checking,
    Newest,
    Newer(String),
    Updating(String),
    /// What failed, by its text's key, and why.
    Failed(&'static str, String),
}

/// How far a subsystem's update is. The app never looks for one by itself.
#[derive(Debug, Clone, Default)]
pub struct Update {
    step: Step,
    version: String,
    /// Distributions run, which an update shuts down.
    runs: bool,
    /// The program said that an update shuts something down.
    stops: bool,
}

impl Update {
    pub fn told(&mut self, report: &Report) {
        // What was known of another version says nothing of this one.
        if self.version != report.version {
            self.step = Step::Unasked;
            self.version = report.version.clone();
        }
        self.runs = report.unreachable || report.instances.iter().any(|one| one.state != "stopped");
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.step, Step::Checking | Step::Updating(_))
    }

    /// `DSL 0.1.0`.
    pub fn title(&self, tag: &str) -> String {
        format!("{} {}", tag.to_uppercase(), self.version)
    }

    pub fn text(&self, texts: &Texts) -> String {
        match &self.step {
            Step::Unasked => String::new(),
            Step::Checking => texts.get("Update_Checking"),
            Step::Newest => texts.get("Update_None"),
            Step::Newer(version) => {
                let newer = texts.fill("Update_New", &[version]);
                match self.shuts_down() {
                    true => format!("{newer}\n{}", texts.get("Update_Stops")),
                    false => newer,
                }
            }
            Step::Updating(_) => texts.get("Update_Doing"),
            Step::Failed(what, why) => texts.fill("Notice", &[&texts.get(what), why]),
        }
    }

    /// What the button does. It says so when it shuts distributions down.
    pub fn button(&self, texts: &Texts) -> String {
        texts.get(match (&self.step, self.shuts_down()) {
            (Step::Newer(_) | Step::Updating(_), true) => "Update_StopDo",
            (Step::Newer(_) | Step::Updating(_), false) => "Update_Do",
            _ => "Update_Check",
        })
    }

    fn shuts_down(&self) -> bool {
        self.runs || self.stops
    }

    /// The words the button has the subsystem's program run; `None` while it does something.
    pub fn press(&mut self) -> Option<Vec<String>> {
        let shuts_down = self.shuts_down();
        let words: &[&str] = match &self.step {
            Step::Checking | Step::Updating(_) => return None,
            Step::Newer(version) => {
                self.step = Step::Updating(version.clone());
                match shuts_down {
                    true => &["update", "--stop"],
                    // Should one have started meanwhile, the program refuses.
                    false => &["update"],
                }
            }
            _ => {
                self.step = Step::Checking;
                &["update", "--check", "--json"]
            }
        };
        Some(words.iter().map(|word| word.to_string()).collect())
    }

    /// The program ended, with what it printed or why it failed.
    pub fn done(&mut self, ended: Result<String, String>) {
        self.step = match (&self.step, ended) {
            (Step::Checking, Ok(printed)) => match serde_json::from_str::<Answer>(&printed) {
                Ok(Answer {
                    newer: Some(newer),
                    stops,
                }) => {
                    self.stops = stops;
                    Step::Newer(newer)
                }
                Ok(Answer { newer: None, .. }) => Step::Newest,
                Err(why) => Step::Failed("Update_Unchecked", why.to_string()),
            },
            (Step::Checking, Err(why)) => Step::Failed("Update_Unchecked", why),
            (Step::Updating(_), Err(why)) => Step::Failed("Update_Failed", why),
            // The version that is told next says that it is installed.
            (Step::Updating(_), Ok(_)) => Step::Unasked,
            (step, _) => step.clone(),
        };
    }
}
