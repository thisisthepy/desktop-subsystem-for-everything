//! A system that is being installed, or was not because of what it says.

use serde::Deserialize;

use crate::report::Offered;
use crate::subsystem::Stop;
use crate::texts::Texts;

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// How much of the download has come, in percent.
    Installing(u8),
    Stopping,
    Failed(String),
}

#[derive(Clone)]
pub struct Installation {
    pub offered: Offered,
    /// The folder that the user named for systems.
    pub folder: Option<String>,
    pub stop: Stop,
    state: State,
}

/// What `install --json` prints.
#[derive(Deserialize)]
struct Line {
    percent: u8,
}

impl Installation {
    pub fn new(offered: Offered, folder: Option<String>) -> Installation {
        Installation {
            offered,
            folder,
            stop: Stop::default(),
            state: State::Installing(0),
        }
    }

    pub fn words(&self) -> Vec<String> {
        let mut words = vec!["install".to_owned(), "--json".to_owned()];
        if let Some(folder) = &self.folder {
            words.extend(["--location".to_owned(), self.offered.first.place_in(folder)]);
        }
        words.push(self.offered.id.clone());
        words
    }

    /// The program printed a line. One that says nothing of how far it is changes nothing of what is shown.
    pub fn told(&mut self, line: &str) {
        if let (State::Installing(_), Ok(line)) = (&self.state, serde_json::from_str::<Line>(line))
        {
            self.state = State::Installing(line.percent);
        }
    }

    /// Stops it. What has come is kept for the next one.
    pub fn cancel(&mut self) {
        if self.can_cancel() {
            self.state = State::Stopping;
            self.stop.stop();
        }
    }

    /// The program ended: whether there is anything left to show of it, and why it was not installed.
    pub fn ended(
        &mut self,
        ended: Result<(), String>,
        texts: &Texts,
    ) -> (bool, Result<(), String>) {
        if self.stop.is_asked() {
            return (false, Err(texts.get("Install_Stopped")));
        }
        if let Err(why) = &ended {
            self.state = State::Failed(why.clone());
        }
        (ended.is_err(), ended)
    }

    pub fn is_installing(&self) -> bool {
        !matches!(self.state, State::Failed(_))
    }

    pub fn can_cancel(&self) -> bool {
        matches!(self.state, State::Installing(_))
    }

    /// How much has come, from 0 to 1. None while nothing says how far it is: before the download, and once
    /// all has come.
    pub fn fraction(&self) -> Option<f64> {
        match self.state {
            State::Installing(percent @ 1..=99) => Some(f64::from(percent) / 100.0),
            _ => None,
        }
    }

    pub fn text(&self, texts: &Texts) -> String {
        match &self.state {
            State::Installing(0) => texts.get("Install_Preparing"),
            State::Installing(100..) => texts.get("Install_Making"),
            State::Installing(percent) => texts.fill("Install_Coming", &[&percent.to_string()]),
            State::Stopping => texts.get("Install_Stopping"),
            State::Failed(why) => texts.fill("Notice", &[&texts.get("Install_Failed"), why]),
        }
    }
}
