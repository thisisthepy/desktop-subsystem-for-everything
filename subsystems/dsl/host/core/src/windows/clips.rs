//! Who holds the clipboard, the primary selection and a drag, among the distributions and the
//! host, and who reads it. An offer says only what there is; its content goes over in pieces
//! when somebody pastes.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Weak};
use std::time::Duration;

use dsx_guest_windows::types::envelope::Body;
use dsx_guest_windows::types::{
    clip_read::What, ClipData, ClipFile, ClipKind, ClipOffer, ClipRead, CursorImage,
};
use dsx_guest_windows::CLIP_PIECE;

use super::guests::Guest;
#[cfg(any(windows, target_os = "linux"))]
use super::paths::Paths;

/// Files, as a list of their addresses.
pub const FILES: &str = "text/uri-list";

/// What is held.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Offer {
    pub mime_types: Vec<String>,
    /// The files of a [`FILES`] offer, in its order.
    pub files: Vec<ClipFile>,
    /// What shows beside the pointer while it is dragged.
    pub icon: Option<CursorImage>,
}

enum Holder {
    /// A guest, and how it numbers the offer.
    Guest(u32, u32),
    /// Another program of the host, and where its files are.
    Host(Vec<PathBuf>),
}

struct Held {
    number: u32,
    holder: Holder,
    offer: Offer,
}

enum Reader {
    /// A guest, and how it numbers the read.
    Guest(u32, u32),
    /// A program of the host's, for as long as its [`ClipReader`] is there.
    Host(mpsc::Sender<ClipData>, Weak<()>),
}

/// What a guest wants of the host's own clip.
#[derive(Debug, Clone, PartialEq)]
pub enum HostRead {
    /// This format of what the host holds.
    Format(String),
    File(PathBuf),
}

/// What the host's side has to do.
#[derive(Debug, PartialEq)]
pub enum Do {
    Nothing,
    /// A guest holds `kind` now, under this number: the host's other programs are offered it.
    Offer(ClipKind, u32, Offer),
    /// Nobody holds `kind` any more.
    Clear(ClipKind),
    /// `guest` reads what a program of the host holds.
    Read {
        guest: u32,
        read: ClipRead,
        what: HostRead,
    },
}

#[derive(Default)]
pub struct Clips {
    guests: HashMap<u32, Guest>,
    /// Where the guests have the files of the host's programs.
    #[cfg(any(windows, target_os = "linux"))]
    paths: Option<Paths>,
    held: HashMap<ClipKind, Held>,
    last_number: u32,
    reads: HashMap<u32, (u32, Reader)>,
    last_read: u32,
}

fn next(last: &mut u32) -> u32 {
    *last = last.wrapping_add(1).max(1);
    *last
}

fn refusal(request: u32, why: &str) -> Body {
    Body::ClipData(ClipData {
        request_id: request,
        end: true,
        error: why.to_owned(),
        ..Default::default()
    })
}

/// Whether every guest is told of the offer; a drag is told only where it is.
fn shared(kind: ClipKind) -> bool {
    matches!(kind, ClipKind::Clipboard | ClipKind::Primary)
}

impl Clips {
    /// One whose guests are told where they have the host's files themselves.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn reaching(paths: Paths) -> Clips {
        Clips {
            paths: Some(paths),
            ..Clips::default()
        }
    }

    /// What `guest` is told of what is held.
    fn told(&self, kind: ClipKind, held: &Held, guest: &Guest) -> Body {
        let mut files = held.offer.files.clone();
        for file in &mut files {
            // A path of one distribution, or of the host, leads nowhere in another.
            file.path.clear();
            file.place.clear();
        }
        #[cfg(any(windows, target_os = "linux"))]
        if let (Holder::Host(there), Some(paths)) = (&held.holder, &self.paths) {
            let in_guest = paths.in_guest(&guest.distribution, there);
            for (file, path) in files.iter_mut().zip(in_guest) {
                file.path = path;
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = guest;
        Body::ClipOffer(ClipOffer {
            kind: kind as i32,
            offer_id: held.number,
            mime_types: held.offer.mime_types.clone(),
            files,
            icon: None,
        })
    }

    /// What is held as `kind`, and its number.
    #[cfg(windows)]
    pub fn held(&self, kind: ClipKind) -> Option<(u32, &Offer)> {
        (self.held.get(&kind)).map(|held| (held.number, &held.offer))
    }

    /// A distribution's compositor connected: it is told what there is to paste.
    pub fn guest_up(&mut self, guest: Guest) {
        for (kind, held) in &self.held {
            if shared(*kind) {
                guest.tell(self.told(*kind, held, &guest));
            }
        }
        self.guests.insert(guest.id, guest);
    }

    /// A distribution's compositor is gone, and with it what its apps held and read. Gives the
    /// kinds nobody holds now.
    pub fn guest_gone(&mut self, guest: u32) -> Vec<ClipKind> {
        self.guests.remove(&guest);
        let mut ended = Vec::new();
        self.reads.retain(|_, (holder, reader)| {
            if *holder == guest {
                if let Reader::Guest(reader, request) = reader {
                    ended.push((*reader, *request));
                }
            }
            // A reader of the host's sees its channel end.
            *holder != guest && !matches!(reader, Reader::Guest(reader, _) if *reader == guest)
        });
        for (reader, request) in ended {
            self.tell(
                reader,
                refusal(request, "the distribution it was copied in ended"),
            );
        }
        let lost: Vec<ClipKind> = self
            .held
            .iter()
            .filter(|(_, held)| matches!(held.holder, Holder::Guest(id, _) if id == guest))
            .map(|(kind, _)| *kind)
            .collect();
        for kind in &lost {
            self.clear(*kind, guest);
        }
        lost
    }

    fn tell(&self, guest: u32, body: Body) {
        if let Some(guest) = self.guests.get(&guest) {
            guest.tell(body);
        }
    }

    fn clear(&mut self, kind: ClipKind, but: u32) {
        self.held.remove(&kind);
        let number = next(&mut self.last_number);
        if shared(kind) {
            for guest in self.guests.values().filter(|guest| guest.id != but) {
                guest.tell(Body::ClipOffer(ClipOffer {
                    kind: kind as i32,
                    offer_id: number,
                    ..Default::default()
                }));
            }
        }
    }

    fn hold(&mut self, kind: ClipKind, holder: Holder, offer: Offer) -> u32 {
        let from = match &holder {
            Holder::Guest(guest, _) => *guest,
            Holder::Host(_) => 0,
        };
        let number = next(&mut self.last_number);
        let held = Held {
            number,
            holder,
            offer,
        };
        if shared(kind) {
            for guest in self.guests.values().filter(|guest| guest.id != from) {
                guest.tell(self.told(kind, &held, guest));
            }
        }
        self.held.insert(kind, held);
        number
    }

    /// A guest's app copied something, or took it away again.
    pub fn guest_offers(&mut self, guest: u32, offer: ClipOffer) -> Do {
        let Ok(kind) = ClipKind::try_from(offer.kind) else {
            return Do::Nothing;
        };
        if kind == ClipKind::Unspecified {
            return Do::Nothing;
        }
        if offer.mime_types.is_empty() {
            let its = matches!(
                self.held.get(&kind),
                Some(Held { holder: Holder::Guest(id, _), .. }) if *id == guest
            );
            if !its {
                return Do::Nothing;
            }
            self.clear(kind, guest);
            return Do::Clear(kind);
        }
        let about = Offer {
            mime_types: offer.mime_types,
            files: offer.files,
            icon: offer.icon,
        };
        let number = self.hold(kind, Holder::Guest(guest, offer.offer_id), about.clone());
        Do::Offer(kind, number, about)
    }

    /// A program of the host holds something now, whose files are at `files`.
    pub fn host_offers(&mut self, kind: ClipKind, mime_types: Vec<String>, files: Vec<PathBuf>) {
        if mime_types.is_empty() {
            self.clear(kind, 0);
            return;
        }
        let about = files
            .iter()
            .map(|path| {
                let about = std::fs::metadata(path).ok();
                let folder = about.as_ref().is_some_and(std::fs::Metadata::is_dir);
                let about = about.filter(std::fs::Metadata::is_file);
                ClipFile {
                    name: path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    size: about.as_ref().map_or(0, std::fs::Metadata::len),
                    size_known: about.is_some(),
                    folder,
                    ..ClipFile::default()
                }
            })
            .collect();
        self.hold(
            kind,
            Holder::Host(files),
            Offer {
                mime_types,
                files: about,
                icon: None,
            },
        );
    }

    /// Tells `guest` of what is held as `kind`, as a drag that came over its windows, and gives
    /// the number the guest knows it by. The guest whose app holds it knows it already.
    pub fn show(&self, kind: ClipKind, guest: u32) -> Option<u32> {
        let held = self.held.get(&kind)?;
        if let Holder::Guest(holder, number) = held.holder {
            if holder == guest {
                return Some(number);
            }
        }
        if let Some(guest) = self.guests.get(&guest) {
            guest.tell(self.told(kind, held, guest));
        }
        Some(held.number)
    }

    /// The guest whose app holds `kind`, and its own number of the offer.
    pub fn holder(&self, kind: ClipKind) -> Option<(u32, u32)> {
        match self.held.get(&kind)?.holder {
            Holder::Guest(guest, number) => Some((guest, number)),
            Holder::Host(_) => None,
        }
    }

    /// A guest reads what another holds.
    pub fn guest_reads(&mut self, guest: u32, mut read: ClipRead) -> Do {
        let request = read.request_id;
        let known = self.reads.iter().find_map(|(ours, (_, reader))| {
            matches!(reader, Reader::Guest(id, its) if (*id, *its) == (guest, request))
                .then_some(*ours)
        });
        let kind = ClipKind::try_from(read.kind).unwrap_or_default();
        let held = self
            .held
            .get(&kind)
            .filter(|held| held.number == read.offer_id);
        let Some(held) = held else {
            // A read that began before the offer changed still ends where it is read from.
            if let Some((ours, holder)) =
                known.and_then(|ours| Some((ours, self.reads.get(&ours)?.0)))
            {
                read.request_id = ours;
                if read.length == 0 {
                    self.reads.remove(&ours);
                }
                self.tell(holder, Body::ClipRead(read));
            } else if read.length > 0 {
                self.tell(guest, refusal(request, "something else was copied since"));
            }
            return Do::Nothing;
        };
        match &held.holder {
            Holder::Guest(holder, number) => {
                let (holder, number) = (*holder, *number);
                let ours = known.unwrap_or_else(|| next(&mut self.last_read));
                if read.length == 0 {
                    self.reads.remove(&ours);
                } else {
                    self.reads
                        .insert(ours, (holder, Reader::Guest(guest, request)));
                }
                read.request_id = ours;
                read.offer_id = number;
                self.tell(holder, Body::ClipRead(read));
                Do::Nothing
            }
            Holder::Host(files) => {
                let what = match &read.what {
                    Some(What::MimeType(name)) => Some(HostRead::Format(name.clone())),
                    Some(What::File(index)) => {
                        files.get(*index as usize).cloned().map(HostRead::File)
                    }
                    None => None,
                };
                match what {
                    Some(what) => Do::Read { guest, read, what },
                    None => {
                        self.tell(guest, refusal(request, "no such file"));
                        Do::Nothing
                    }
                }
            }
        }
    }

    /// A piece of what a guest holds, for whoever asked.
    pub fn guest_gives(&mut self, guest: u32, mut data: ClipData) {
        let ours = data.request_id;
        let Some((holder, reader)) = self.reads.get(&ours) else {
            return;
        };
        if *holder != guest {
            return;
        }
        let ended = data.end || !data.error.is_empty();
        let gone = match reader {
            Reader::Guest(reader, request) => {
                data.request_id = *request;
                self.tell(*reader, Body::ClipData(data));
                false
            }
            Reader::Host(reader, _) => reader.send(data).is_err(),
        };
        if ended || gone {
            self.reads.remove(&ours);
        }
    }

    /// A reader of `what` of offer `number`, for a program of the host that pastes. It is read on
    /// a thread of its own: every piece waits for the guest.
    pub fn host_reads(&mut self, kind: ClipKind, number: u32, what: What) -> Option<ClipReader> {
        let held = self.held.get(&kind).filter(|held| held.number == number)?;
        let Holder::Guest(holder, offer_id) = held.holder else {
            return None;
        };
        let guest = self.guests.get(&holder)?.clone();
        self.reads.retain(
            |_, (_, reader)| !matches!(reader, Reader::Host(_, there) if there.strong_count() == 0),
        );
        let request = next(&mut self.last_read);
        let (sender, answers) = mpsc::channel();
        let there = Arc::new(());
        let reader = Reader::Host(sender, Arc::downgrade(&there));
        self.reads.insert(request, (holder, reader));
        Some(ClipReader {
            guest,
            asks: ClipRead {
                request_id: request,
                kind: kind as i32,
                offer_id,
                what: Some(what),
                offset: 0,
                length: CLIP_PIECE,
            },
            answers,
            piece: Vec::new(),
            taken: 0,
            ended: false,
            patience: None,
            _there: there,
        })
    }
}

/// Opens a file or a folder of the user's for a guest that pastes it and has no path to it.
#[cfg(any(windows, target_os = "linux"))]
pub fn open(path: &std::path::Path) -> io::Result<Box<dyn Read + Send>> {
    if std::fs::metadata(path)?.is_dir() {
        return Ok(Box::new(dsx_files::folder_stream::Packer::new(path)?));
    }
    Ok(Box::new(std::fs::File::open(path)?))
}

/// Reads a clip of a guest's from beginning to end.
pub struct ClipReader {
    guest: Guest,
    asks: ClipRead,
    answers: mpsc::Receiver<ClipData>,
    piece: Vec<u8>,
    taken: usize,
    ended: bool,
    /// How long a piece may take; `None` where nobody else waits for the reader.
    patience: Option<Duration>,
    _there: Arc<()>,
}

impl ClipReader {
    /// Gives up on an app that does not answer in `patience`: a program of the host waits.
    #[cfg(windows)]
    pub fn within(mut self, patience: Duration) -> ClipReader {
        self.patience = Some(patience);
        self
    }
}

impl Read for ClipReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while self.taken == self.piece.len() {
            if self.ended {
                return Ok(0);
            }
            self.guest.tell(Body::ClipRead(self.asks.clone()));
            let answer = match self.patience {
                Some(patience) => (self.answers.recv_timeout(patience)).map_err(|why| match why {
                    mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                    mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe,
                }),
                None => (self.answers.recv()).map_err(|_| io::ErrorKind::BrokenPipe),
            };
            let data = answer.map_err(|why| {
                self.ended = why == io::ErrorKind::BrokenPipe;
                io::Error::from(why)
            })?;
            self.ended = data.end || !data.error.is_empty() || data.data.is_empty();
            if !data.error.is_empty() {
                return Err(io::Error::other(data.error));
            }
            self.asks.offset += data.data.len() as u64;
            self.piece = data.data.to_vec();
            self.taken = 0;
        }
        let length = buffer.len().min(self.piece.len() - self.taken);
        buffer[..length].copy_from_slice(&self.piece[self.taken..self.taken + length]);
        self.taken += length;
        Ok(length)
    }
}

impl Drop for ClipReader {
    fn drop(&mut self) {
        if !self.ended {
            // Nobody reads the rest.
            self.asks.length = 0;
            self.guest.tell(Body::ClipRead(self.asks.clone()));
        }
    }
}

/// The reads of the guests' that the host answers, each on a thread of its own.
#[derive(Default)]
pub struct Gives(HashMap<(u32, u32), Giving>);

struct Giving {
    /// How much the reader asked for next.
    asks: mpsc::Sender<u32>,
    there: Weak<()>,
}

impl Gives {
    /// Whether `read` asks for the next piece of a read that is answered already.
    pub fn goes_on(&mut self, guest: u32, read: &ClipRead) -> bool {
        let at = (guest, read.request_id);
        let Some(giving) = self.0.get(&at) else {
            return false;
        };
        // One that ended is asked for no more.
        if giving.asks.send(read.length).is_err() || read.length == 0 {
            self.0.remove(&at);
        }
        true
    }

    /// Answers `read` with what `from` gives, which is called on the read's thread.
    pub fn start<R: Read>(
        &mut self,
        guest: Guest,
        read: &ClipRead,
        from: impl FnOnce() -> io::Result<R> + Send + 'static,
    ) {
        if read.length == 0 {
            return;
        }
        let (asks, asked) = mpsc::channel();
        let _ = asks.send(read.length);
        let there = Arc::new(());
        self.0.retain(|_, giving| giving.there.strong_count() > 0);
        let request = read.request_id;
        let giving = Giving {
            asks,
            there: Arc::downgrade(&there),
        };
        let at = (guest.id, request);
        let started = std::thread::Builder::new()
            .name("dsl-clip-give".into())
            .spawn(move || {
                let _there = there;
                give(&guest, request, from(), &asked);
            });
        if started.is_ok() {
            self.0.insert(at, giving);
        }
    }

    pub fn guest_gone(&mut self, guest: u32) {
        self.0.retain(|(reader, _), _| *reader != guest);
    }
}

/// Gives `from` to a guest, as much at a time as it asks for.
fn give(guest: &Guest, request: u32, from: io::Result<impl Read>, asked: &mpsc::Receiver<u32>) {
    let answer = |data: Vec<u8>, end: bool, error: String| {
        guest.tell(Body::ClipData(ClipData {
            request_id: request,
            data: data.into(),
            end,
            error,
        }));
    };
    let mut from = match from {
        Ok(from) => from,
        Err(error) => return answer(Vec::new(), true, error.to_string()),
    };
    while let Ok(length) = asked.recv() {
        let length = length.min(CLIP_PIECE);
        if length == 0 {
            return;
        }
        let mut piece = Vec::new();
        match from
            .by_ref()
            .take(u64::from(length))
            .read_to_end(&mut piece)
        {
            Ok(count) => {
                let end = count < length as usize;
                answer(piece, end, String::new());
                if end {
                    return;
                }
            }
            Err(error) => return answer(Vec::new(), true, error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::guests::tests::listening;
    use super::*;

    const TEXT: &str = "text/plain;charset=utf-8";

    fn text_offer(number: u32) -> ClipOffer {
        ClipOffer {
            kind: ClipKind::Clipboard as i32,
            offer_id: number,
            mime_types: vec![TEXT.to_owned()],
            files: Vec::new(),
            icon: None,
        }
    }

    fn read(request: u32, number: u32, offset: u64) -> ClipRead {
        ClipRead {
            request_id: request,
            kind: ClipKind::Clipboard as i32,
            offer_id: number,
            what: Some(What::MimeType(TEXT.to_owned())),
            offset,
            length: CLIP_PIECE,
        }
    }

    #[test]
    fn lfr5_what_one_distribution_copies_another_pastes() {
        let mut clips = Clips::default();
        let (one, to_one) = listening(1);
        let (two, to_two) = listening(2);
        clips.guest_up(one);
        clips.guest_up(two);
        let Do::Offer(ClipKind::Clipboard, number, _) = clips.guest_offers(1, text_offer(40))
        else {
            panic!("the host is not offered it");
        };
        let Ok(Body::ClipOffer(offered)) = to_two.try_recv() else {
            panic!("the other distribution is not offered it");
        };
        assert_eq!(offered.offer_id, number);
        assert!(to_one.try_recv().is_err(), "its own is not offered back");

        assert_eq!(clips.guest_reads(2, read(9, number, 0)), Do::Nothing);
        let Ok(Body::ClipRead(asked)) = to_one.try_recv() else {
            panic!("the app is not asked");
        };
        assert_eq!(asked.offer_id, 40);
        clips.guest_gives(
            1,
            ClipData {
                request_id: asked.request_id,
                data: b"hello".to_vec().into(),
                ..Default::default()
            },
        );
        match to_two.try_recv() {
            Ok(Body::ClipData(data)) => {
                assert_eq!((data.request_id, &data.data[..]), (9, &b"hello"[..]))
            }
            other => panic!("{other:?}"),
        }
        // The next piece is of the same read.
        clips.guest_reads(2, read(9, number, 5));
        assert!(matches!(to_one.try_recv(), Ok(Body::ClipRead(next))
            if next.request_id == asked.request_id && next.offset == 5));
        // Its distribution ends: the reader hears so, and there is nothing to paste.
        assert_eq!(clips.guest_gone(1), [ClipKind::Clipboard]);
        assert!(matches!(to_two.try_recv(), Ok(Body::ClipData(data)) if !data.error.is_empty()));
        assert!(
            matches!(to_two.try_recv(), Ok(Body::ClipOffer(offer)) if offer.mime_types.is_empty())
        );
    }

    #[test]
    fn lfr5_the_host_reads_a_guests_clip_a_piece_at_a_time() {
        let mut clips = Clips::default();
        let (one, to_one) = listening(1);
        clips.guest_up(one);
        let Do::Offer(kind, number, _) = clips.guest_offers(1, text_offer(3)) else {
            panic!("the host is not offered it");
        };
        let mut reader = clips
            .host_reads(kind, number, What::MimeType(TEXT.to_owned()))
            .unwrap();
        let reading = std::thread::spawn(move || {
            let mut text = String::new();
            reader.read_to_string(&mut text).map(|_| text)
        });
        for (piece, end) in [("one ", false), ("two", false), ("", true)] {
            let Ok(Body::ClipRead(asked)) = to_one.recv() else {
                panic!("the app is not asked");
            };
            clips.guest_gives(
                1,
                ClipData {
                    request_id: asked.request_id,
                    data: piece.as_bytes().to_vec().into(),
                    end,
                    ..Default::default()
                },
            );
        }
        assert_eq!(reading.join().unwrap().unwrap(), "one two");
        // A paste of what is not held any more has nothing to read.
        clips.guest_offers(1, text_offer(4));
        assert!(clips
            .host_reads(kind, number, What::MimeType(TEXT.to_owned()))
            .is_none());
    }

    #[test]
    fn lfr5_a_reader_that_stops_says_so() {
        let mut clips = Clips::default();
        let (one, to_one) = listening(1);
        clips.guest_up(one);
        let Do::Offer(kind, number, _) = clips.guest_offers(1, text_offer(3)) else {
            panic!("the host is not offered it");
        };
        drop(clips.host_reads(kind, number, What::MimeType(TEXT.to_owned())));
        assert!(matches!(to_one.try_recv(), Ok(Body::ClipRead(read)) if read.length == 0));
    }

    #[test]
    fn lfr5_a_guest_reads_the_hosts_files_by_their_place_in_the_offer() {
        let mut clips = Clips::default();
        let (one, to_one) = listening(1);
        clips.guest_up(one);
        let file = PathBuf::from("/home/me/notes.txt");
        clips.host_offers(
            ClipKind::Clipboard,
            vec![FILES.to_owned()],
            vec![file.clone()],
        );
        let Ok(Body::ClipOffer(offer)) = to_one.try_recv() else {
            panic!("the guest is not offered it");
        };
        assert_eq!(offer.files[0].name, "notes.txt");
        assert!(offer.files[0].path.is_empty());
        let mut asks = read(1, offer.offer_id, 0);
        asks.what = Some(What::File(0));
        assert!(matches!(clips.guest_reads(1, asks.clone()),
            Do::Read { guest: 1, what: HostRead::File(path), .. } if path == file));
        asks.what = Some(What::File(1));
        assert_eq!(clips.guest_reads(1, asks), Do::Nothing);
        assert!(matches!(to_one.try_recv(), Ok(Body::ClipData(data)) if !data.error.is_empty()));
    }

    #[test]
    fn lfr5_a_reader_that_a_program_waits_for_gives_up_on_an_app_that_hangs() {
        let mut clips = Clips::default();
        let (one, _to_one) = listening(1);
        clips.guest_up(one);
        let Do::Offer(kind, number, _) = clips.guest_offers(1, text_offer(3)) else {
            panic!("the host is not offered it");
        };
        let what = What::MimeType(TEXT.to_owned());
        let mut reader = clips.host_reads(kind, number, what).unwrap();
        reader.patience = Some(Duration::from_millis(1));
        let why = reader.read(&mut [0; 4]).unwrap_err();
        assert_eq!(why.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn lfr5_a_guest_reads_a_clip_of_the_hosts_as_fast_as_it_asks() {
        let (one, to_one) = listening(1);
        let mut gives = Gives::default();
        let mut ask = |length| {
            let read = ClipRead {
                request_id: 4,
                length,
                ..Default::default()
            };
            if !gives.goes_on(1, &read) {
                gives.start(one.clone(), &read, || Ok(&b"hello"[..]));
            }
        };
        for (length, piece, last) in [(3, &b"hel"[..], false), (3, &b"lo"[..], true)] {
            ask(length);
            let Ok(Body::ClipData(data)) = to_one.recv() else {
                panic!("nothing came");
            };
            assert_eq!((&data.data[..], data.end), (piece, last));
        }
    }

    #[test]
    fn lfr5_a_guest_is_given_as_much_as_it_asks_for() {
        let (guest, told) = listening(1);
        let (asks, asked) = mpsc::channel();
        for length in [4, 4, 4] {
            asks.send(length).unwrap();
        }
        give(&guest, 7, Ok(&b"notebook"[..]), &asked);
        let pieces: Vec<(Vec<u8>, bool)> = std::iter::from_fn(|| told.try_recv().ok())
            .map(|body| match body {
                Body::ClipData(data) => (data.data.to_vec(), data.end),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            pieces,
            [
                (b"note".to_vec(), false),
                (b"book".to_vec(), false),
                (Vec::new(), true)
            ]
        );
    }
}
