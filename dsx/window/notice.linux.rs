//! A notice as a notification of the desktop's (`org.freedesktop.Notifications`), which has its two answers as
//! actions, wherever the desktop shows them.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::Value;

use super::{About, Answer, Own, Text};

const NAME: &str = "org.freedesktop.Notifications";
const FIRST: &str = "first";
const SECOND: &str = "second";

/// The one that is shown, for whoever takes it back.
static SHOWN: Mutex<Option<(Proxy<'static>, u32)>> = Mutex::new(None);

pub fn show(text: &Text, _: &About, own: &Own) -> Answer {
    ask(text, own).unwrap_or_else(|why| {
        eprintln!("the desktop shows no notification: {why}");
        Answer::Unseen
    })
}

fn ask(text: &Text, own: &Own) -> zbus::Result<Answer> {
    let session = Connection::session()?;
    let desktop = Proxy::new(&session, NAME, "/org/freedesktop/Notifications", NAME)?;
    // Before it is shown, so that no answer is missed.
    let answers = desktop.receive_all_signals()?;
    let actions = [FIRST, &text.first, SECOND, &text.second];
    let hints = HashMap::from([("urgency", Value::U8(1))]);
    // It stays until it is answered.
    let shown = (
        own.name,
        0u32,
        "",
        &*text.title,
        &*text.body,
        &actions[..],
        hints,
        0i32,
    );
    let number: u32 = desktop.call("Notify", &shown)?;
    *SHOWN.lock().unwrap_or_else(PoisonError::into_inner) = Some((desktop, number));
    for answer in answers {
        let header = answer.header();
        match header.member().map(|member| member.as_str()) {
            Some("ActionInvoked") => {
                let (of, action): (u32, String) = answer.body().deserialize()?;
                match action.as_str() {
                    FIRST if of == number => return Ok(Answer::First),
                    SECOND if of == number => return Ok(Answer::Second),
                    _ => {}
                }
            }
            Some("NotificationClosed") => {
                let (of, _): (u32, u32) = answer.body().deserialize()?;
                if of == number {
                    return Ok(Answer::Closed);
                }
            }
            _ => {}
        }
    }
    Ok(Answer::Unseen)
}

/// Takes the notification back.
pub fn leave() {
    let shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((desktop, number)) = &*shown {
        let _ = desktop.call_method("CloseNotification", &(*number,));
    }
}
