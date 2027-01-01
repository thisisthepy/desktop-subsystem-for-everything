//! A file of the guest's system whose content comes a piece at a time: the kernel's process asks for what it
//! reads, and a program beside its container has it brought.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dsx_files::bytes::Bytes;
use dsx_files::errno;
use dsx_files::folder::{
    Bringing, Connect, Folders, Offered, PieceNews, Reconnects, Waiter, Waits, READ,
};
use dsx_files::pieces::{Pieces, Sums, PIECE};
use dsx_process::link_listener::{connect_passing, Carries, Keeper, LinkListener};

/// How long a test waits for one thing. None of them takes a second on a computer that has nothing else to do.
const PATIENCE: Duration = Duration::from_secs(60);

thread_local! {
    /// Who brings the pieces in this thread's test, and when it began to.
    static NOW: RefCell<(Weak<Bringing>, Option<Instant>)> = const { RefCell::new((Weak::new(), None)) };
}

/// The test waited for too long. It says where, and what is on its way.
#[track_caller]
fn stuck() -> ! {
    let by = NOW.with_borrow(|(by, _)| by.upgrade());
    panic!("nothing came of this in {PATIENCE:?}: {by:#?}");
}

/// Lets others go on, for a loop that looks for something.
#[track_caller]
fn yields() {
    let began = NOW.with_borrow(|(_, began)| *began);
    if began.is_some_and(|began| began.elapsed() > 2 * PATIENCE) {
        stuck();
    }
    std::thread::yield_now();
}

trait Soon<T> {
    /// The next one, which another thread sends.
    fn soon(&self) -> T;
}

impl<T> Soon<T> for Receiver<T> {
    #[track_caller]
    fn soon(&self) -> T {
        self.recv_timeout(PATIENCE).unwrap_or_else(|_| stuck())
    }
}

trait Ends<T> {
    /// What the thread gives, which comes to its end by itself.
    fn ends(self) -> T;
}

impl<T> Ends<T> for JoinHandle<T> {
    #[track_caller]
    fn ends(self) -> T {
        while !self.is_finished() {
            yields();
        }
        self.join().unwrap()
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        // A socket's path is short on every host.
        let folder = std::env::temp_dir().join(format!("dsx-come-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(folder.join("system")).unwrap();
        Scratch(std::fs::canonicalize(folder).unwrap())
    }

    fn place(&self) -> String {
        if cfg!(windows) {
            let name = self.0.file_name().unwrap().to_string_lossy();
            format!(r"\\.\pipe\{name}")
        } else {
            self.0.join("place").display().to_string()
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where the pieces come from. Each may be held until the test lets it go, or refused.
struct From {
    file: Vec<u8>,
    held: Mutex<BTreeMap<u64, bool>>,
    /// The computer has no connection, and how many were held that find that out.
    away: AtomicBool,
    late: AtomicUsize,
    /// The pieces that belong together, and those of a long file, when there is one.
    together: Range<u64>,
    long: Mutex<Option<Range<u64>>>,
    /// How often nobody was to read any more for a while.
    rested: AtomicUsize,
    changed: Condvar,
    /// How often each piece was read here.
    read: Mutex<BTreeMap<u64, usize>>,
}

impl From {
    /// Holds a piece from now on, or refuses it.
    fn hold(&self, piece: u64, refused: bool) {
        self.held.lock().unwrap().insert(piece, refused);
    }

    fn let_go(&self, piece: u64) {
        self.held.lock().unwrap().remove(&piece);
        self.changed.notify_all();
    }

    fn times(&self, piece: u64) -> usize {
        let read = self.read.lock().unwrap();
        read.get(&piece).copied().unwrap_or(0)
    }
}

impl Bytes for From {
    fn read(&self, at: u64, into: &mut [u8]) -> io::Result<()> {
        let piece = at / PIECE;
        if self.away.load(Ordering::SeqCst) {
            // It may be a while until that is found out.
            let mut held = self.held.lock().unwrap();
            if held.contains_key(&piece) {
                self.late.fetch_add(1, Ordering::SeqCst);
            }
            while held.contains_key(&piece) {
                held = self.changed.wait(held).unwrap();
            }
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        *self.read.lock().unwrap().entry(piece).or_default() += 1;
        let mut held = self.held.lock().unwrap();
        while let Some(refused) = held.get(&piece) {
            if *refused {
                return Err(io::ErrorKind::ConnectionRefused.into());
            }
            held = self.changed.wait(held).unwrap();
        }
        self.file.read(at, into)
    }

    fn along(&self, part: Range<u64>) -> io::Result<Vec<Range<u64>>> {
        let is_of = |file: &Range<u64>| part.start < file.end && file.start < part.end;
        let files = [
            Some(self.together.clone()),
            self.long.lock().unwrap().clone(),
        ];
        let files: Vec<_> = files.into_iter().flatten().filter(is_of).collect();
        Ok(if files.is_empty() { vec![part] } else { files })
    }

    /// After piece 5 three others are read.
    fn more(&self, part: Range<u64>) -> io::Result<Vec<Range<u64>>> {
        let is_of = part.start == 5 * PIECE;
        Ok(is_of.then_some(8 * PIECE..11 * PIECE).into_iter().collect())
    }

    fn rest(&self) {
        self.rested.fetch_add(1, Ordering::SeqCst);
    }
}

/// Says whether there is a connection, in the host's place.
type Tell = Box<dyn Fn(bool) + Send + Sync>;

/// The two programs, and the file open in the kernel's.
struct Both {
    scratch: Scratch,
    whole: Vec<u8>,
    from: Arc<From>,
    offered: Arc<Offered>,
    folders: Arc<Folders>,
    open: u64,
    by: Arc<Bringing>,
    follows: Mutex<Receiver<Tell>>,
    /// Whether who asks for the host's word goes on once it has it.
    begins: Arc<(Mutex<bool>, Condvar)>,
    news: Mutex<Receiver<()>>,
    goes: Mutex<Receiver<()>>,
}

const PATH: &str = "/system.erofs";

/// A file of twenty pieces and a shorter one.
fn both(name: &str) -> Both {
    both_of(name, 20 * PIECE + 100)
}

fn both_of(name: &str, length: u64) -> Both {
    let scratch = Scratch::new(name);
    let whole: Vec<u8> = (0..length).map(|at| (at / 13 % 251) as u8).collect();
    let folder = scratch.0.join("system");
    let sums = Sums::of(&mut &whole[..]).unwrap();
    let pieces = Pieces::make(&folder.join("system.erofs"), sums).unwrap();
    let from = Arc::new(From {
        file: whole.clone(),
        held: Mutex::default(),
        away: AtomicBool::new(false),
        late: AtomicUsize::new(0),
        together: 14 * PIECE + 5..17 * PIECE - 5,
        long: Mutex::default(),
        rested: AtomicUsize::new(0),
        changed: Condvar::new(),
        read: Mutex::default(),
    });
    let offered = Arc::new(Offered::new());
    // The host's word on the connection is the test's to give, once somebody asked for it.
    let (follow, follows) = channel::<Tell>();
    let follow: Mutex<Sender<_>> = Mutex::new(follow);
    let begins = Arc::new((Mutex::new(true), Condvar::new()));
    let gate = Arc::clone(&begins);
    let reconnects: Reconnects = Box::new(move |tell| {
        follow.lock().unwrap().send(tell).unwrap();
        // The host may take its time after it said the first word.
        let (is_open, opened) = &*gate;
        drop(opened.wait_while(is_open.lock().unwrap(), |is_open| !*is_open));
        Ok(Box::new(()))
    });
    let by = Bringing::with_connection(Arc::new(pieces), Arc::clone(&from) as _, reconnects);
    NOW.set((Arc::downgrade(&by), Some(Instant::now())));
    offered.bring("a", PATH, Arc::clone(&by));
    offered.lend("a", &folder).unwrap();

    let place = scratch.place();
    let mut listener = LinkListener::bind(&place, Carries::Bytes, None).unwrap();
    let serves = Arc::clone(&offered);
    std::thread::spawn(move || {
        while let Ok(connection) = listener.accept_passing() {
            let serves = Arc::clone(&serves);
            std::thread::spawn(move || serves.serve(connection));
        }
    });
    let folders = Folders::new(&[]).unwrap();
    let (tell, news) = channel();
    let tell = Mutex::new(tell);
    let (goes, wanted) = channel();
    let goes = Mutex::new(goes);
    folders.on_pieces(move |news| {
        let to = match news {
            PieceNews::Came => &tell,
            PieceNews::Goes => &goes,
        };
        let _ = to.lock().unwrap().send(());
    });
    let connect = Connect::new(move || connect_passing(&place, Keeper::User));
    folders.follow(connect).unwrap();
    let number = folders.find("a").unwrap();
    let (open, about) = folders.open(number, PATH.as_bytes(), READ).unwrap();
    assert_eq!(about.size, whole.len() as u64);
    assert_eq!(folders.comes(open), Ok(true));
    Both {
        scratch,
        whole,
        from,
        offered,
        folders: Arc::new(folders),
        open,
        by,
        follows: Mutex::new(follows),
        begins,
        news: Mutex::new(news),
        goes: Mutex::new(wanted),
    }
}

impl Both {
    fn ready(&self, piece: u64, asked: &mut u64) -> Result<Option<u64>, u32> {
        self.folders.ready(self.open, piece * PIECE, 4096, asked)
    }

    /// As the kernel waits: until it is told, and then asks again.
    #[track_caller]
    fn wait(&self, piece: u64, asked: &mut u64) -> Result<u64, u32> {
        let news = self.news.lock().unwrap();
        loop {
            match self.ready(piece, asked) {
                Ok(Some(compared)) => return Ok(compared),
                Ok(None) | Err(errno::EAGAIN) => {}
                Err(why) => return Err(why),
            }
            news.soon();
        }
    }

    fn is_whole(&self, piece: u64) -> bool {
        let at = (piece * PIECE) as usize;
        let mut bytes = vec![0; 4096];
        self.folders.read(self.open, at as u64, &mut bytes).unwrap();
        bytes == self.whole[at..at + 4096]
    }
}

#[test]
fn x_fr36_a_piece_that_takes_long_holds_up_no_other() {
    let both = both("slow");
    both.from.hold(3, false);
    let mut slow = 0;
    assert_eq!(both.ready(3, &mut slow), Ok(None));
    // The next one comes meanwhile, and one that is there is there.
    assert_eq!(both.wait(7, &mut 0), Ok(1));
    assert!(both.is_whole(7));
    assert_eq!(both.ready(7, &mut 0), Ok(Some(0)), "it is compared once");
    assert_eq!(both.ready(3, &mut slow), Ok(None));
    assert_eq!(
        both.ready(3, &mut 0),
        Ok(None),
        "another waits for the same"
    );
    both.from.let_go(3);
    assert_eq!(both.wait(3, &mut slow), Ok(1));
    assert!(both.is_whole(3));
    assert_eq!(both.from.times(3), 1, "it is got once for all who wait");
    // A stretch over two pieces needs both, the last of which is shorter.
    let length = 2 * PIECE;
    let stretch = |asked: &mut u64| {
        both.folders
            .ready(both.open, 18 * PIECE + 100, length, asked)
    };
    let mut asked = 0;
    while stretch(&mut asked).unwrap().is_none() {
        both.news.lock().unwrap().soon();
    }
    let past = both.folders.ready(both.open, 20 * PIECE, 101, &mut 0);
    assert_eq!(past, Err(errno::EINVAL));
}

#[test]
fn x_fr36_a_piece_that_does_not_come_is_an_error_and_can_be_asked_for_again() {
    let both = both("refused");
    both.from.hold(5, true);
    assert_eq!(both.wait(5, &mut 0), Err(errno::EIO));
    // Who asks anew after that hears nothing of the old answer.
    both.from.let_go(5);
    assert_eq!(both.wait(5, &mut 0), Ok(1));
    assert!(both.is_whole(5));
}

#[test]
fn x_fr36_with_a_piece_comes_what_belongs_to_it_and_nobody_waits_for_that() {
    let both = both("along");
    both.from.hold(16, false);
    assert_eq!(both.wait(15, &mut 0), Ok(1));
    // One of them is held, and no other piece is for that.
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    let mut asked = 0;
    assert_eq!(both.ready(16, &mut asked), Ok(None));
    both.from.let_go(16);
    assert_eq!(both.wait(16, &mut asked), Ok(1));
    assert_eq!(both.wait(14, &mut 0), Ok(1));
    for piece in 14..17 {
        assert_eq!(both.from.times(piece), 1, "piece {piece} is asked for once");
    }
    assert_eq!((both.from.times(13), both.from.times(17)), (0, 0));
}

#[test]
fn x_fr36_of_a_long_file_comes_as_much_more_as_was_read_of_it() {
    let both = both("long");
    *both.from.long.lock().unwrap() = Some(0..12 * PIECE);
    let news = both.news.lock().unwrap();
    let come = |pieces: &[u64]| {
        while !pieces.iter().all(|&piece| both.by.pieces().has(piece)) {
            news.soon();
        }
    };
    both.folders.ready(both.open, 2 * PIECE, 1, &mut 0).unwrap();
    come(&[2, 3, 4, 5]);
    // The others are not wanted for it. Of four that were read, four more come: those behind it first.
    let is_there = |piece: u64| both.by.pieces().has(piece);
    assert!(![0, 1, 6, 7, 8, 9, 10, 11].into_iter().any(is_there));
    both.folders.ready(both.open, 9 * PIECE, 1, &mut 0).unwrap();
    come(&[9, 10, 11, 8, 7]);
    assert!(![0, 1, 6].into_iter().any(is_there));
}

#[test]
fn x_fr36_what_the_pieces_are_made_of_stays_until_a_program_ended() {
    let both = both("made-of");
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    assert_eq!(both.wait(4, &mut 0), Ok(1));
    assert_eq!(both.from.rested.load(Ordering::SeqCst), 0);
    both.folders.used(both.open, 4, true).unwrap();
    while both.from.rested.load(Ordering::SeqCst) == 0 {
        yields();
    }
}

#[test]
fn x_fr38_what_belongs_with_a_piece_comes_by_itself_and_holds_up_nobody() {
    let both = both("more");
    both.from.hold(8, false);
    // The one that is read comes, and its reader waits for no other.
    assert_eq!(both.wait(5, &mut 0), Ok(1));
    // Those others come behind it in the same answer, and the first is held. Who reads something else has it all
    // the same.
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    assert!(!both.by.pieces().has(8));
    both.from.let_go(8);
    let news = both.news.lock().unwrap();
    while !(8..11).all(|piece| both.by.pieces().has(piece)) {
        news.soon();
    }
    assert!((8..11).all(|piece| both.from.times(piece) == 1));
    assert!(!both.by.pieces().has(7) && !both.by.pieces().has(11));
    assert_eq!(both.by.pieces().kept().count(), 0, "nobody chose them");
}

#[test]
fn x_fr36_who_reads_what_is_on_its_way_waits_for_that_and_asks_no_more() {
    let both = both("joins");
    both.from.hold(8, false);
    let (told, went) = std::sync::mpsc::channel();
    both.by.on_stream(move |one| {
        let _ = told.send(*one);
    });
    assert_eq!(both.wait(5, &mut 0), Ok(1));
    let mut asked = 0;
    assert_eq!(both.ready(9, &mut asked), Ok(None));
    // Somebody else reads something else. What is on its way goes on until the one that waits has its piece.
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    both.from.let_go(8);
    assert_eq!(both.wait(9, &mut asked), Ok(1));
    assert_eq!(both.wait(10, &mut 0), Ok(1));
    assert!([3, 5, 8, 9, 10]
        .iter()
        .all(|&piece| both.from.times(piece) == 1));
    // It is told of once it ended, which is after its last piece is there.
    let first = went.iter().find(|one| one.pieces == 4).unwrap();
    // The one that waited for piece 9 joined it, and the next one too unless piece 10 was there already.
    assert_eq!(first.waited, 1, "{first:?}");
    assert!((1..=2).contains(&first.joined), "{first:?}");
}

#[test]
fn x_fr36_as_the_guest_starts_only_what_it_reads_comes() {
    let both = both("starts");
    both.by.hold_more();
    assert_eq!(both.wait(5, &mut 0), Ok(1));
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    assert_eq!(both.by.pieces().here().count(), 2);
    assert!((8..11).all(|piece| both.from.times(piece) == 0));
    // What the user asked for comes once it started. Nothing comes for what the start read a little of.
    both.by.have([12].into_iter());
    assert_eq!(both.from.times(12), 0);
    both.by.go_on_with_more();
    let news = both.news.lock().unwrap();
    while !both.by.pieces().has(12) {
        news.soon();
    }
    assert!((8..11).all(|piece| both.from.times(piece) == 0));
}

#[test]
fn x_fr37_nobody_is_held_up_as_the_guest_starts_without_a_connection() {
    let both = both("starts-away");
    both.by.get_now(&[3]).unwrap();
    both.by.hold_more();
    both.from.away.store(true, Ordering::SeqCst);
    let mut asked = 0;
    assert_eq!(both.ready(6, &mut asked), Ok(None));
    let connected = both.follows.lock().unwrap().soon();
    connected(false);
    assert_eq!(both.wait(6, &mut asked), Err(errno::EIO));
    // From here on it is known, and nobody is asked again.
    assert_eq!(both.wait(7, &mut 0), Err(errno::EIO));
    assert_eq!(both.wait(3, &mut 0), Ok(1), "what is there is there");
    assert!(both.by.go_on_with_more(), "it is told");
    // They come with the connection, for the next start.
    let of = Arc::clone(&both.by);
    let all = std::thread::spawn(move || of.have_all(&[6, 7, 12]));
    both.from.away.store(false, Ordering::SeqCst);
    connected(true);
    all.ends().unwrap();
    assert!([6, 7, 12].iter().all(|&piece| both.by.pieces().has(piece)));
    assert_eq!(both.wait(6, &mut 0), Ok(1), "who reads it now has it");
    both.by.hold_more();
    assert!(!both.by.go_on_with_more());
}

#[test]
fn x_fr36_what_nobody_waits_for_makes_way_for_who_waits_and_goes_on_after() {
    let both = both_of("makes-way", 100 * PIECE);
    both.from.hold(8, false);
    both.from.hold(3, false);
    // Nobody waits for these, and the first does not come yet. They are so many that they would be in the way for long.
    both.by.have(8..90);
    while both.from.times(8) == 0 {
        yields();
    }
    // Somebody waits for another now. With the first one the rest is left for later.
    let mut asked = 0;
    assert_eq!(both.ready(3, &mut asked), Ok(None));
    while both.from.times(3) == 0 {
        yields();
    }
    both.from.let_go(8);
    let news = both.news.lock().unwrap();
    while !both.by.pieces().has(8) {
        news.soon();
    }
    assert_eq!((both.from.times(9), both.from.times(10)), (0, 0));
    drop(news);
    both.from.let_go(3);
    assert_eq!(both.wait(3, &mut asked), Ok(1));
    let news = both.news.lock().unwrap();
    while !(9..90).all(|piece| both.by.pieces().has(piece)) {
        news.soon();
    }
    assert_eq!(both.from.times(8), 1);
}

#[test]
fn x_nfr11_pieces_go_once_the_kernel_let_go_of_them_and_those_in_use_stay() {
    let both = Arc::new(both("goes"));
    for piece in [3, 4, 5] {
        assert_eq!(both.wait(piece, &mut 0), Ok(1));
    }
    let of = Arc::clone(&both);
    let leaves = std::thread::spawn(move || of.by.leave(&[3, 4, 5, 19], true).unwrap());
    both.goes.lock().unwrap().soon();
    let mut numbers = [0; 2];
    let mut all: Vec<u64> = Vec::new();
    while let count @ 1.. = both.folders.goes(both.open, &mut numbers).unwrap() {
        all.extend(&numbers[..count]);
    }
    // Piece 19 is not there.
    assert_eq!(all, [3, 4, 5].map(|piece| piece | Folders::UNUSED));
    assert!(
        both.by.pieces().has(3),
        "nothing goes before the kernel says so"
    );
    both.folders.left(both.open, 3, true).unwrap();
    both.folders.left(both.open, 4, false).unwrap();
    both.folders.left(both.open, 5, true).unwrap();
    assert_eq!(leaves.ends(), [3, 5]);
    let pieces = both.by.pieces();
    assert_eq!(
        [3, 4, 5].map(|piece| pieces.has(piece)),
        [false, true, false]
    );
    // Who reads it next has it come again.
    let mut asked = 0;
    assert_eq!(both.wait(3, &mut asked), Ok(1));
    assert!(both.is_whole(3));
    assert_eq!(both.from.times(3), 2);
    // With nobody who has the file open there is nobody to ask.
    both.folders.close(both.open);
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while both.by.leave(&[3], false).unwrap().is_empty() {
        assert!(std::time::Instant::now() < end);
    }
    assert!(!pieces.has(3));
}

#[test]
fn x_nfr11_a_full_volume_has_room_once_pieces_went_and_none_when_nothing_could_go() {
    let both = both("room");
    for piece in 0..6 {
        assert_eq!(both.wait(piece, &mut 0), Ok(1));
    }
    let (mib, folder) = (1 << 20, 0);
    let answer = |number: u64| {
        let news = both.news.lock().unwrap();
        loop {
            if let Some(made) = both.folders.room_made(number) {
                return made;
            }
            news.soon();
        }
    };
    // Nobody could make any: the answer comes all the same.
    let number = both.folders.want_room(both.open, folder, mib).unwrap();
    assert!(number > 0);
    assert!(!answer(number));
    let asked = Arc::new(Mutex::new(Vec::new()));
    both.by.on_full({
        let asked = Arc::clone(&asked);
        move |bytes| {
            asked.lock().unwrap().push(bytes);
            true
        }
    });
    // Of an open file and of a folder, on the same volume.
    for open in [both.open, 0] {
        let number = both.folders.want_room(open, folder, 100 * mib).unwrap();
        assert!(answer(number));
    }
    assert_eq!(*asked.lock().unwrap(), [100 * mib; 2]);
    // With the end of who could make some nobody waits for ever.
    both.offered.end();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        match both.folders.want_room(both.open, folder, mib).unwrap() {
            0 => break,
            number if !answer(number) => break,
            _ => assert!(std::time::Instant::now() < end),
        }
    }
}

#[test]
fn x_nfr11_what_goes_first_is_free_room_for_the_guest() {
    let both = both("spare");
    let free = || both.folders.space(0, b"/").unwrap().1;
    let pieces = both.by.pieces();
    let some: Vec<u64> = (0..18).collect();
    both.by.get_now(&some).unwrap();
    // The host's own programs write meanwhile, so what is free is only about as it was.
    let spare = 18 * PIECE;
    let without = |free: u64| free - spare;
    pieces.keep(&some, true).unwrap();
    let kept = free();
    pieces.keep(&some, false).unwrap();
    let now = without(free());
    println!("{kept} bytes are free, and {now} without what could go");
    assert_eq!(both.folders.spare_of(both.open), Ok(spare));
    // What the kernel looked at is not sure to go.
    assert_eq!(both.wait(3, &mut 0), Ok(1));
    assert_eq!(both.folders.spare_of(both.open), Ok(spare - PIECE));
}

#[test]
fn x_fr38_what_the_kernel_was_shown_rests_and_is_told_from_what_it_was_not() {
    let both = Arc::new(both("rests"));
    both.by.get_now(&[3, 4, 5]).unwrap();
    for piece in [3, 4] {
        assert_eq!(both.wait(piece, &mut 0), Ok(1));
    }
    let of = Arc::clone(&both);
    let rests = std::thread::spawn(move || of.by.rest_all(&[3, 4, 5]).unwrap());
    both.goes.lock().unwrap().soon();
    let mut numbers = [0; 8];
    let count = both.folders.goes(both.open, &mut numbers).unwrap();
    assert_eq!(
        numbers[..count],
        [3, 4].map(|piece| piece | Folders::UNUSED)
    );
    both.folders.left(both.open, 3, true).unwrap();
    // A program has this one.
    both.folders.left(both.open, 4, false).unwrap();
    assert_eq!(rests.ends(), [3, 4].into());
    // All are on the disk still, and nothing is asked for to read one again.
    assert!([3, 4, 5].iter().all(|&piece| both.by.pieces().has(piece)));
    assert_eq!(both.ready(3, &mut 0), Ok(Some(1)), "it is compared anew");
    assert_eq!(both.from.times(3), 1);
}

#[test]
fn x_fr38_what_programs_used_is_told() {
    let both = both("used");
    let (tell, told) = channel();
    let tell = Mutex::new(tell);
    both.by
        .on_used(move |pieces| tell.lock().unwrap().send(pieces.to_vec()).unwrap());
    // As pieces are shown first nobody is woken for each, and with the end of a program all are told.
    both.folders.used(both.open, 3, false).unwrap();
    both.folders.used(both.open, 4, false).unwrap();
    assert!(told.try_recv().is_err());
    both.folders.used(both.open, 4, true).unwrap();
    assert_eq!(told.soon(), [3, 4, 4]);
    // Or with the end of the file.
    both.folders.used(both.open, 6, false).unwrap();
    both.folders.close(both.open);
    assert_eq!(told.soon(), [6]);
}

#[test]
fn x_nfr11_a_folder_that_was_taken_back_can_go_while_a_piece_is_on_its_way() {
    let both = both("back-again");
    both.from.hold(3, false);
    assert_eq!(both.ready(3, &mut 0), Ok(None));
    let folder = both.scratch.0.join("system");
    // The kernel has it open.
    let busy = both.offered.take_back("a").unwrap_err();
    assert_eq!(busy.kind(), io::ErrorKind::ResourceBusy);
    both.folders.close(both.open);
    both.offered.take_back("a").unwrap();
    std::fs::rename(&folder, both.scratch.0.join("elsewhere")).unwrap();
    both.from.let_go(3);
}

#[test]
fn x_fr37_a_piece_waits_for_a_connection_and_comes_once_there_is_one() {
    let both = both("away");
    both.from.away.store(true, Ordering::SeqCst);
    let mut asked = 0;
    assert_eq!(both.ready(6, &mut asked), Ok(None));
    // Whoever has the pieces brought asks the host now, and nobody hears of an error.
    let tell = both.follows.lock().unwrap().soon();
    assert_eq!(both.by.away(), 1);
    assert!(both.news.lock().unwrap().try_recv().is_err());
    // The connection is another, and still leads nowhere: it goes on waiting, and is known to.
    tell(true);
    both.news.lock().unwrap().soon();
    assert_eq!(both.ready(6, &mut asked), Err(errno::EAGAIN));
    both.from.away.store(false, Ordering::SeqCst);
    // Whether that was before the last try or after it, this is one more.
    tell(true);
    assert_eq!(both.wait(6, &mut asked), Ok(1));
    assert!(both.is_whole(6));
}

#[test]
fn x_fr37_who_waits_without_a_connection_is_told_of_and_may_be_ended() {
    let both = both("waits");
    let (tell, told) = channel();
    let tell = Mutex::new(tell);
    both.by
        .on_waits(move |what| tell.lock().unwrap().send(what).unwrap());
    both.from.away.store(true, Ordering::SeqCst);
    let mut asked = 0;
    assert_eq!(both.ready(6, &mut asked), Ok(None));
    let connected = both.follows.lock().unwrap().soon();
    connected(false);
    both.news.lock().unwrap().soon();
    assert_eq!(both.ready(6, &mut asked), Err(errno::EAGAIN));
    // Two threads of one program, and another program.
    let waits = |number: u64, how: u64| {
        let name = &b"python3"[..];
        both.folders
            .waits(both.open, (number, 7), how, name)
            .unwrap()
    };
    assert!(!waits(70, Folders::BEGINS | Folders::AT_TERMINAL));
    assert!(!waits(70, Folders::BEGINS | Folders::AT_TERMINAL));
    assert!(!waits(80, Folders::BEGINS));
    let waiter = |number: u64, at_terminal: bool| {
        Waits::Begins(Waiter {
            number,
            seen: 7,
            at_terminal,
            name: "python3".into(),
        })
    };
    assert_eq!(told.soon(), waiter(70, true));
    assert_eq!(told.soon(), waiter(80, false));
    // The user tries again, which leads nowhere.
    both.by.try_again();
    assert_eq!(told.soon(), Waits::StillAway);
    // Then the user has one of them ended.
    both.by.close(70);
    let news = both.news.lock().unwrap();
    while !waits(70, 0) {
        news.soon();
    }
    assert!(!waits(80, 0));
    waits(70, Folders::ENDS);
    waits(70, Folders::ENDS);
    assert_eq!(told.soon(), Waits::Ends(70));
    // The other goes on once there is a connection.
    both.from.away.store(false, Ordering::SeqCst);
    connected(true);
    drop(news);
    assert_eq!(both.wait(6, &mut asked), Ok(1));
    waits(80, Folders::ENDS);
    assert_eq!(told.soon(), Waits::Ends(80));
}

#[test]
fn x_fr37_a_piece_that_comes_says_that_the_connection_is_back() {
    let both = both("back");
    both.from.away.store(true, Ordering::SeqCst);
    let mut asked = 0;
    assert_eq!(both.ready(6, &mut asked), Ok(None));
    let _tell = both.follows.lock().unwrap().soon();
    both.from.away.store(false, Ordering::SeqCst);
    assert_eq!(both.wait(9, &mut 0), Ok(1));
    assert_eq!(both.wait(6, &mut asked), Ok(1));
}

#[test]
fn x_fr37_what_nobody_waits_for_goes_on_once_there_is_a_connection() {
    let both = both("goes-on");
    both.from.away.store(true, Ordering::SeqCst);
    both.by.have([3, 6, 7].into_iter());
    let tell = both.follows.lock().unwrap().soon();
    // The user removes one meanwhile, which does not come after all.
    both.by.leave(&[3], false).unwrap();
    both.from.away.store(false, Ordering::SeqCst);
    tell(true);
    let news = both.news.lock().unwrap();
    while ![6, 7].iter().all(|&piece| both.by.pieces().has(piece)) {
        news.soon();
    }
    assert!(!both.by.pieces().has(3));
    assert_eq!((both.from.times(3), both.from.times(6)), (0, 1));
}

#[test]
fn x_fr37_a_piece_that_fails_as_the_host_is_first_asked_is_not_lost() {
    let both = both("first-asked");
    both.from.away.store(true, Ordering::SeqCst);
    // Who has the first one brought asks the host, and has its first word before that is done.
    *both.begins.0.lock().unwrap() = false;
    let (mut one, mut other) = (0, 0);
    assert_eq!(both.ready(6, &mut one), Ok(None));
    let tell = both.follows.lock().unwrap().soon();
    tell(true);
    // Another does not come either. It is asked for once more, and waits then as the first does.
    assert_eq!(both.ready(7, &mut other), Ok(None));
    while both.by.away() < 2 {
        yields();
    }
    assert!(
        both.follows.lock().unwrap().try_recv().is_err(),
        "the host is asked once"
    );
    // Both programs hear that it may take long.
    for (piece, asked) in [(6, &mut one), (7, &mut other)] {
        while both.ready(piece, asked) != Err(errno::EAGAIN) {
            both.news.lock().unwrap().soon();
        }
    }
    *both.begins.0.lock().unwrap() = true;
    both.begins.1.notify_all();
    both.from.away.store(false, Ordering::SeqCst);
    tell(true);
    assert_eq!(both.wait(6, &mut one), Ok(1));
    assert_eq!(both.wait(7, &mut other), Ok(1));
}

#[test]
fn x_fr37_the_host_is_followed_as_long_as_a_piece_waits() {
    let both = both("followed");
    both.from.away.store(true, Ordering::SeqCst);
    let mut asked = 0;
    assert_eq!(both.ready(6, &mut asked), Ok(None));
    let tell = both.follows.lock().unwrap().soon();
    // This one gets nothing, and looks each time whether anybody still waits: also in the moment in which the piece
    // waits no more and nobody gets it yet.
    let (of, over) = (Arc::clone(&both.by), Arc::new(AtomicBool::new(false)));
    let is_over = Arc::clone(&over);
    let looks = std::thread::spawn(move || {
        while !is_over.load(Ordering::SeqCst) {
            of.get_now(&[]).unwrap();
        }
    });
    for _ in 0..300 {
        tell(true);
        while both.by.away() == 0 {
            yields();
        }
    }
    over.store(true, Ordering::SeqCst);
    looks.ends();
    let again = both.follows.lock().unwrap().try_recv();
    assert!(again.is_err(), "the host was no longer followed");
    both.from.away.store(false, Ordering::SeqCst);
    tell(true);
    assert_eq!(both.wait(6, &mut asked), Ok(1));
}

#[test]
fn x_fr37_what_fails_as_the_connection_comes_back_is_asked_for_once_more() {
    let both = both("comes-back");
    both.from.away.store(true, Ordering::SeqCst);
    both.by.have([3].into_iter());
    let tell = both.follows.lock().unwrap().soon();
    tell(false);
    both.from.hold(6, false);
    // This one waits for it from before it fails. Who came later would only ask for it again.
    let of = Arc::clone(&both.by);
    let all = std::thread::spawn(move || of.have_all(&[6]));
    while both.from.late.load(Ordering::SeqCst) == 0 {
        yields();
    }
    // That one finds only after this that there was none as it was asked for.
    both.from.away.store(false, Ordering::SeqCst);
    tell(true);
    both.from.let_go(6);
    all.ends().unwrap();
    // Nor does it keep back what was to come with the connection.
    while !both.by.pieces().has(3) {
        yields();
    }
}

#[test]
fn x_fr37_what_nobody_waits_for_goes_on_as_another_piece_comes() {
    let both = both("goes-on-too");
    both.from.away.store(true, Ordering::SeqCst);
    both.by.have([6].into_iter());
    let _tell = both.follows.lock().unwrap().soon();
    both.from.away.store(false, Ordering::SeqCst);
    // The host says nothing, as when only the server was away.
    assert_eq!(both.wait(9, &mut 0), Ok(1));
    let news = both.news.lock().unwrap();
    while !both.by.pieces().has(6) {
        news.soon();
    }
}

#[test]
fn x_fr36_who_waits_hears_that_the_program_that_brings_the_pieces_ended() {
    let both = both("ended");
    both.from.hold(2, false);
    let mut asked = 0;
    assert_eq!(both.ready(2, &mut asked), Ok(None));
    assert_eq!(both.wait(4, &mut 0), Ok(1));
    both.offered.end();
    assert_eq!(both.wait(2, &mut asked), Err(errno::EIO));
    assert_eq!(both.ready(6, &mut 0), Err(errno::EIO));
    // What was found right before stays.
    assert_eq!(both.ready(4, &mut 0), Ok(Some(0)));
    both.from.let_go(2);
}

#[test]
fn x_fr36_a_piece_that_is_not_right_on_the_disk_comes_again() {
    let both = both("wrong");
    assert_eq!(both.wait(8, &mut 0), Ok(1));
    // As a computer that lost its power may leave one: the note says it is there.
    let file = both.scratch.0.join("system/system.erofs");
    both.folders.close(both.open);
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[8 * PIECE as usize + 9] ^= 1;
    std::fs::write(&file, bytes).unwrap();
    let number = both.folders.find("a").unwrap();
    let (open, _) = both.folders.open(number, PATH.as_bytes(), READ).unwrap();
    assert_eq!(both.folders.comes(open), Ok(true));
    let both = Both { open, ..both };
    assert_eq!(both.wait(8, &mut 0), Ok(1));
    assert!(both.is_whole(8));
    assert_eq!(both.from.times(8), 2);
}

#[test]
fn x_fr36_a_file_that_nobody_brings_is_not_read_as_zeros() {
    let scratch = Scratch::new("nobody");
    let folder = scratch.0.join("system");
    std::fs::write(folder.join("whole"), [1; 5000]).unwrap();
    let sums = Sums::of(&mut &[2; 5000][..]).unwrap();
    drop(Pieces::make(&folder.join("part"), sums).unwrap());
    let folders = Folders::new(&[("a".to_owned(), folder)]).unwrap();
    let number = folders.find("a").unwrap();
    let (whole, _) = folders.open(number, b"/whole", READ).unwrap();
    assert_eq!(folders.comes(whole), Ok(false));
    let (part, _) = folders.open(number, b"/part", READ).unwrap();
    assert_eq!(folders.comes(part), Err(errno::EIO));
}
