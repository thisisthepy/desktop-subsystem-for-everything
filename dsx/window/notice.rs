//! What the user is told while something waits for the internet, with two answers to choose from.
//!
//! A program of its own shows it, which the subsystem has run with [`WORD`] ([`run`]), since a service has no window
//! and a dialog takes a thread for itself. That program ends with the user's answer, or as its input does: whoever has something told
//! drops the [`Notice`] when it is no longer so.
//!
//! On Windows it is a dialog in the look of the system's, over the window of the program that it is about when
//! that has one, or a notification for a program at a terminal, which a dialog would be in the way of. On Linux
//! it is the desktop's own notification, and on macOS an alert.

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{ChildStdin, Command, ExitCode, Stdio};

use crate::widget_windows::ScreenRect;
use dsx_base::ui_language::UiLanguage;

#[cfg(target_os = "linux")]
#[path = "notice.linux.rs"]
mod host;
#[cfg(target_os = "macos")]
#[path = "notice.macos.rs"]
mod host;
#[cfg(windows)]
#[path = "notice.mingw.rs"]
mod host;
mod words;

/// The word that has the program show one.
pub const WORD: &str = "--notice";

/// How the user answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The first of the two buttons, and the second.
    First,
    Second,
    /// It was closed.
    Closed,
    /// It could not be shown.
    Unseen,
}

impl Answer {
    const CODES: [(Answer, u8); 4] = [
        (Answer::First, 10),
        (Answer::Second, 11),
        (Answer::Closed, 0),
        (Answer::Unseen, 1),
    ];

    fn code(self) -> u8 {
        let found = Self::CODES.iter().find(|(answer, _)| *answer == self);
        found.map_or(1, |(_, code)| *code)
    }

    fn of(code: Option<i32>) -> Self {
        let is_it = |one: &&(Answer, u8)| code == Some(one.1.into());
        let found = Self::CODES.iter().find(is_it);
        found.map_or(Self::Unseen, |(answer, _)| *answer)
    }
}

/// What there is to tell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum About {
    /// A program waits for a part of itself or of what it needs: try again, or close the app.
    Waits {
        name: String,
        /// The guest that it runs in, and the number that the others there know it by.
        guest: String,
        number: u64,
        at_terminal: bool,
    },
    /// An app that the user opens is not on this computer, and so much is to come: open it when there is a
    /// connection, or cancel.
    Absent { name: String, bytes: u64 },
}

impl About {
    fn arguments(&self) -> Vec<String> {
        match self {
            About::Waits {
                name,
                guest,
                number,
                at_terminal,
            } => vec![
                "waits".to_owned(),
                name.clone(),
                guest.clone(),
                number.to_string(),
                if *at_terminal { "terminal" } else { "" }.to_owned(),
            ],
            About::Absent { name, bytes } => {
                vec!["absent".to_owned(), name.clone(), bytes.to_string()]
            }
        }
    }

    fn read(arguments: &[String]) -> Option<Self> {
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        Some(match arguments[..] {
            ["waits", name, guest, number, place] => About::Waits {
                name: name.to_owned(),
                guest: guest.to_owned(),
                number: number.parse().ok()?,
                at_terminal: place == "terminal",
            },
            ["absent", name, bytes] => About::Absent {
                name: name.to_owned(),
                bytes: bytes.parse().ok()?,
            },
            _ => return None,
        })
    }
}

/// Whose notices the program shows.
#[derive(Clone, Copy)]
pub struct Own {
    /// The subsystem's name as the user knows it.
    pub name: &'static str,
    pub language: UiLanguage,
    /// Where the window is of the program with a number in a guest, on a host where a notice is shown over it. None
    /// for a program without one.
    pub window_of: fn(&str, u64) -> Option<ScreenRect>,
}

/// The words of one, in the user's language.
struct Text {
    title: String,
    body: String,
    first: String,
    second: String,
}

/// Something that the user is told, for as long as this is there.
pub struct Notice(#[allow(dead_code)] ChildStdin);

impl Notice {
    /// Has the user told. `answered` hears the answer, on a thread that sleeps until then, also after this was
    /// dropped. `program` is the one that shows it.
    pub fn show(
        program: &Path,
        about: &About,
        answered: impl FnOnce(Answer) + Send + 'static,
    ) -> Result<Self, String> {
        let at = |why: std::io::Error| format!("{}: {why}", program.display());
        let mut child = Command::new(program)
            .arg(WORD)
            .args(about.arguments())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(at)?;
        let input = child.stdin.take().ok_or("a notice has no input")?;
        std::thread::Builder::new()
            .name("notice".into())
            .spawn(move || {
                let code = child.wait().ok().and_then(|status| status.code());
                answered(Answer::of(code));
            })
            .map_err(|why| why.to_string())?;
        Ok(Self(input))
    }
}

/// Shows what the words after [`WORD`] say, and ends the program with the answer.
pub fn run(arguments: &[OsString], own: &Own) -> ExitCode {
    let arguments: Vec<String> = (arguments.iter())
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    let Some(about) = About::read(&arguments) else {
        return Answer::Unseen.code().into();
    };
    std::thread::spawn(|| {
        // Whoever had it shown says nothing more, and leaves or drops it.
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        host::leave();
        std::process::exit(Answer::Closed.code().into());
    });
    let answer = host::show(&words::text(&about, own.language), &about, own);
    answer.code().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr37_what_there_is_to_tell_reaches_the_program_that_shows_it() {
        let all = [
            About::Waits {
                name: "python3".into(),
                guest: "ubuntu-24.04".into(),
                number: 812,
                at_terminal: true,
            },
            About::Absent {
                name: "Text Editor".into(),
                bytes: 12 << 20,
            },
        ];
        for about in all {
            assert_eq!(About::read(&about.arguments()), Some(about));
        }
        assert_eq!(About::read(&["absent".into(), "x".into()]), None);
        for (answer, code) in Answer::CODES {
            assert_eq!(answer.code(), code);
            assert_eq!(Answer::of(Some(code.into())), answer);
        }
        // One that crashed told nobody anything.
        assert_eq!(Answer::of(None), Answer::Unseen);
    }
}
