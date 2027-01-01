//! Something that the user opens while what it needs is not on this computer and there is no connection: the user is
//! told, with how much is to come, and it opens once there is a connection.

use std::path::Path;
use std::sync::mpsc::{channel, Sender};

use dsx_files::folder::Reconnects;

use crate::notice::{About, Answer, Notice};

enum News {
    Connected(bool),
    Answered(Answer),
}

/// Whether to open `name`, of which `bytes` are to come: at once when the computer has a connection, and else as soon as
/// it has one. False when the user cancels. `program` shows the notice.
pub fn may_open(
    reconnects: &Reconnects,
    program: &Path,
    name: &str,
    bytes: u64,
) -> Result<bool, String> {
    wait(reconnects, &|tell| {
        let answered = move |answer| {
            let _ = tell.send(News::Answered(answer));
        };
        let name = name.to_owned();
        Notice::show(program, &About::Absent { name, bytes }, answered)
    })
}

fn wait<T>(
    reconnects: &Reconnects,
    show: &dyn Fn(Sender<News>) -> Result<T, String>,
) -> Result<bool, String> {
    let (tell, news) = channel();
    let connected = tell.clone();
    // The host says at once how it is, and then each time it is another.
    let _follows = reconnects(Box::new(move |is_so| {
        let _ = connected.send(News::Connected(is_so));
    }))
    .map_err(|why| why.to_string())?;
    let mut notice = None;
    let mut was_told = false;
    loop {
        match news.recv() {
            Ok(News::Connected(true)) | Err(_) => return Ok(true),
            Ok(News::Connected(false)) if !was_told => {
                was_told = true;
                notice = Some(show(tell.clone())?);
            }
            Ok(News::Connected(false)) => {}
            // It opens as soon as there is a connection, without a word more.
            Ok(News::Answered(Answer::First)) => notice = None,
            Ok(News::Answered(Answer::Second | Answer::Closed)) => return Ok(false),
            Ok(News::Answered(Answer::Unseen)) => {
                drop(notice);
                return Err("it is not on this computer yet, which has no connection".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// What the host and the user say, one after the other, once the notice is there.
    fn after(first: bool, then: Vec<News>) -> (Result<bool, String>, usize) {
        let shown = Arc::new(Mutex::new(0));
        let reconnects: Reconnects = Box::new(move |tell| {
            tell(first);
            Ok(Box::new(()))
        });
        let then = Mutex::new(Some(then));
        let done = wait(&reconnects, &|tell| {
            *shown.lock().unwrap() += 1;
            for one in then.lock().unwrap().take().into_iter().flatten() {
                let _ = tell.send(one);
            }
            Ok(())
        });
        let shown = *shown.lock().unwrap();
        (done, shown)
    }

    #[test]
    fn x_fr37_an_app_that_is_not_here_is_told_of_first_and_opens_with_the_connection() {
        let answered = |answer| News::Answered(answer);
        // With a connection nobody is told anything.
        assert_eq!(after(true, Vec::new()), (Ok(true), 0));
        // It comes back before the user answers, or after.
        assert_eq!(after(false, vec![News::Connected(true)]), (Ok(true), 1));
        let later = vec![
            answered(Answer::First),
            News::Connected(false),
            News::Connected(true),
        ];
        assert_eq!(after(false, later), (Ok(true), 1));
        for no in [Answer::Second, Answer::Closed] {
            assert_eq!(after(false, vec![answered(no)]), (Ok(false), 1));
        }
        assert!(after(false, vec![answered(Answer::Unseen)]).0.is_err());
    }
}
