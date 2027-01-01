//! The notices of a service that runs in no session of the user's, shown by a program in that session, on every host
//! alike.
//!
//! The service keeps them on a [`dsx_window::notice_board::Board`]. The program that keeps the guest's windows
//! watches them through the local API ([`follow_in_background`]), has each shown for as long as it is so, and hands
//! back what the user chose. When its connection ends, what it shows goes with it, and it shows what there still is
//! once it is connected again.

use std::collections::{BTreeMap, HashMap};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use dsx_process::follower::{Log, Reconnect, ServiceStarts};
use dsx_protocol::host_api::decode;
use dsx_protocol::host_api::types::{
    self, envelope::Body, host_notice, request, response, Envelope, HostNoticeChoice,
};
use dsx_transport::{Closer, Connection, Connector, Stop, TransportError};
use dsx_window::notice::{About, Answer, Notice};
use dsx_window::notice_board::Board;

use crate::client::{
    stream_closer, stream_sender, wait_limit, Client, ClientError, StreamSender, Subsystem,
    UNTIL_CLOSED,
};
use crate::service::Outbox;

fn to_wire(number: u64, about: About) -> types::HostNotice {
    let about = match about {
        About::Waits {
            name,
            guest,
            number,
            at_terminal,
        } => host_notice::About::Waits(types::ProgramWaits {
            name,
            guest,
            number,
            at_terminal,
        }),
        About::Absent { name, bytes } => {
            host_notice::About::Absent(types::AppAbsent { name, bytes })
        }
    };
    types::HostNotice {
        notice_id: number,
        about: Some(about),
    }
}

fn from_wire(notice: types::HostNotice) -> Option<(u64, About)> {
    let about = match notice.about? {
        host_notice::About::Waits(waits) => About::Waits {
            name: waits.name,
            guest: waits.guest,
            number: waits.number,
            at_terminal: waits.at_terminal,
        },
        host_notice::About::Absent(absent) => About::Absent {
            name: absent.name,
            bytes: absent.bytes,
        },
    };
    Some((notice.notice_id, about))
}

const CHOICES: [(Answer, HostNoticeChoice); 4] = [
    (Answer::First, HostNoticeChoice::First),
    (Answer::Second, HostNoticeChoice::Second),
    (Answer::Closed, HostNoticeChoice::Closed),
    (Answer::Unseen, HostNoticeChoice::Unseen),
];

fn choice_of(answer: Answer) -> HostNoticeChoice {
    let found = CHOICES.iter().find(|(one, _)| *one == answer);
    found.map_or(HostNoticeChoice::Unseen, |(_, choice)| *choice)
}

/// Tells one watch what changed on the board since the last time.
#[derive(Default)]
pub(crate) struct Told(BTreeMap<u64, About>);

impl Told {
    /// False once the client cannot be reached.
    pub(crate) fn tell(&mut self, board: &Board, out: &Outbox) -> bool {
        let now = board.now();
        for number in self.0.keys().filter(|number| !now.contains_key(number)) {
            let gone = types::HostNoticeGone { notice_id: *number };
            if !out.send(Body::HostNoticeGone(gone)) {
                return false;
            }
        }
        for (number, about) in now.iter().filter(|one| !self.0.contains_key(one.0)) {
            if !out.send(Body::HostNotice(to_wire(*number, about.clone()))) {
                return false;
            }
        }
        self.0 = now;
        true
    }
}

/// Hands a frame of a client that watches the notices to the board. An error says why its connection is to end.
pub(crate) fn hear(board: &Board, frame: &[u8]) -> Result<(), String> {
    let answer = match decode(frame) {
        Ok(Envelope {
            body: Some(Body::HostNoticeAnswer(answer)),
        }) => answer,
        Ok(_) => return Err("something other than an answer".into()),
        Err(why) => return Err(format!("an unreadable frame ({why})")),
    };
    let choice = CHOICES
        .iter()
        .find(|(_, choice)| *choice as i32 == answer.choice);
    let Some((said, _)) = choice else {
        return Err(format!("the unknown answer {}", answer.choice));
    };
    board.answer(answer.notice_id, *said);
    Ok(())
}

/// What a watch of the notices says ([`NoticeStream::next`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoticeNews {
    /// The user is to be told, until they answer or it is gone.
    Tell(u64, About),
    Gone(u64),
}

/// The notices for the caller, from [`Client::watch_notices`].
pub struct NoticeStream<S> {
    connection: Box<dyn Connection>,
    names: PhantomData<fn() -> S>,
}

impl<S> NoticeStream<S> {
    /// What the service says next, waiting at most `timeout` ([`UNTIL_CLOSED`]: with no limit). `Ok(None)` means that
    /// nothing came in time; an error, that the connection has ended.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<NoticeNews>, ClientError<S>> {
        let frame = match self.connection.recv(wait_limit(timeout)) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        let news = match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::HostNotice(notice)),
            }) => from_wire(notice).map(|(number, about)| NoticeNews::Tell(number, about)),
            Ok(Envelope {
                body: Some(Body::HostNoticeGone(gone)),
            }) => Some(NoticeNews::Gone(gone.notice_id)),
            Ok(_) => None,
            Err(error) => return Err(ClientError::Malformed(error.to_string())),
        };
        let news = news.ok_or_else(|| ClientError::Malformed("expected a notice".into()))?;
        Ok(Some(news))
    }

    /// Ends this stream from another thread: a `next` waiting now returns an error at once.
    pub fn closer(&self) -> Result<Closer, ClientError<S>> {
        stream_closer(&*self.connection)
    }

    /// A handle that answers from another thread while this one waits in `next`.
    pub fn sender(&self) -> Result<StreamSender<S>, ClientError<S>> {
        stream_sender(&*self.connection)
    }
}

impl<S> StreamSender<S> {
    /// Says how the user answered the notice `number`, on a stream of [`Client::watch_notices`].
    pub fn answer_notice(&mut self, number: u64, answer: Answer) -> Result<(), ClientError<S>> {
        self.send(Body::HostNoticeAnswer(types::HostNoticeAnswer {
            notice_id: number,
            choice: choice_of(answer) as i32,
        }))
    }
}

impl<S> Client<S> {
    /// Watches what the service has the user told: the notices there are, then each that comes or goes. The
    /// connection carries nothing else from here on but the answers, so the client is used up.
    pub fn watch_notices(mut self) -> Result<NoticeStream<S>, ClientError<S>> {
        let watch = request::Body::WatchNotices(types::WatchNotices {});
        match self.exchange(watch, self.timeout())? {
            response::Body::Done(_) => Ok(NoticeStream {
                connection: self.into_connection(),
                names: PhantomData,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the notices are watched".into(),
            )),
        }
    }
}

/// Shows one, and calls the other with the user's answer.
type Shows<'a, T> = &'a dyn Fn(&About, Box<dyn FnOnce(Answer) + Send>) -> Result<T, String>;

/// Has `show` show the caller's notices until `stop`, each until it is answered or gone, for which what `show` gave
/// is dropped. Nothing wakes it but what the service says; between connections it waits as [`Reconnect`] says.
pub fn follow<S: Subsystem, T>(
    stop: &Stop,
    starts: &mut dyn ServiceStarts,
    mut connect: impl FnMut() -> Result<Client<S>, ClientError<S>>,
    show: Shows<'_, T>,
    log: &dyn Fn(&str),
) {
    let mut reach = Reconnect::new(starts);
    // Said once each time the service cannot be followed, not at every try.
    let mut was_said = false;
    while reach.next(stop) {
        let watched = connect()
            .and_then(Client::watch_notices)
            .and_then(|stream| {
                let (closer, sender) = (stream.closer()?, stream.sender()?);
                Ok((stream, closer, sender))
            });
        let (mut stream, closer, sender) = match watched {
            Ok(watched) => watched,
            Err(why) => {
                if !std::mem::replace(&mut was_said, true) {
                    log(&format!(
                        "no notice is shown until the service answers: {why}"
                    ));
                }
                continue;
            }
        };
        was_said = false;
        let _closing = stop.close_on_stop(closer);
        let sender = Arc::new(Mutex::new(sender));
        let mut shown = HashMap::new();
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(NoticeNews::Tell(number, about))) => {
                    let sender = Arc::clone(&sender);
                    let answers = move |answer| {
                        let mut sender = sender.lock().unwrap_or_else(PoisonError::into_inner);
                        // Without the connection the service has nobody to hear.
                        let _ = sender.answer_notice(number, answer);
                    };
                    match show(&about, Box::new(answers.clone())) {
                        Ok(one) => drop(shown.insert(number, one)),
                        Err(why) => {
                            log(&format!("a notice is not shown: {why}"));
                            answers(Answer::Unseen);
                        }
                    }
                }
                Ok(Some(NoticeNews::Gone(number))) => drop(shown.remove(&number)),
                Ok(None) => {}
                Err(why) => {
                    if !stop.is_stopped() {
                        log(&format!("the watch of the notices ended: {why}"));
                    }
                    break;
                }
            }
        }
        reach.ended();
    }
}

/// Follows the notices on a thread of its own for as long as the process lasts. This program shows each itself, run
/// again with [`dsx_window::notice::WORD`]. `build` names it to the service.
pub fn follow_in_background<S: Subsystem>(
    mut connector: Box<dyn Connector>,
    mut starts: Box<dyn ServiceStarts>,
    build: String,
    log: Log,
) -> std::io::Result<()> {
    let program = std::env::current_exe()?;
    let name = format!("{}-notices", S::IDENTITY.desktop_id);
    let run = move || {
        follow(
            &Stop::new(),
            &mut *starts,
            || Client::<S>::connect(&mut *connector, &build, Duration::from_secs(5)),
            &|about, answered| Notice::show(&program, about, answered),
            &*log,
        );
    };
    thread::Builder::new().name(name).spawn(run).map(drop)
}
