//! A notice as an alert of macOS's own. macOS shows a notification with
//! answers only for a program that the user let do so.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use super::{About, Answer, Own, Text};

/// What is said is an argument, so nothing in it is read as a script. The last button is the one on the right,
/// which Return presses.
const SCRIPT: &str = "on run argv\n\
    set answer to display alert (item 1 of argv) message (item 2 of argv) \
    buttons {item 4 of argv, item 3 of argv} default button 2\n\
    if button returned of answer is (item 3 of argv) then return \"first\"\n\
    return \"second\"\n\
    end run";

static ALERT: Mutex<Option<Child>> = Mutex::new(None);

pub fn show(text: &Text, _: &About, _: &Own) -> Answer {
    let alert = Command::new("/usr/bin/osascript")
        .args(["-e", SCRIPT, &text.title, &text.body])
        .args([&text.first, &text.second])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn();
    let mut alert = match alert {
        Ok(alert) => alert,
        Err(why) => {
            eprintln!("osascript: {why}");
            return Answer::Unseen;
        }
    };
    let output = alert.stdout.take();
    *ALERT.lock().unwrap_or_else(PoisonError::into_inner) = Some(alert);
    let mut said = String::new();
    if let Some(mut output) = output {
        let _ = output.read_to_string(&mut said);
    }
    match said.trim() {
        "first" => Answer::First,
        "second" => Answer::Second,
        _ => Answer::Unseen,
    }
}

/// Takes the alert away.
pub fn leave() {
    if let Some(alert) = &mut *ALERT.lock().unwrap_or_else(PoisonError::into_inner) {
        let _ = alert.kill();
    }
}
