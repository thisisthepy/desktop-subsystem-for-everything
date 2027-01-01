//! A kernel's process has the files of the folders that a program beside its container offers,
//! over the place that program listens at, and has them no more once they are taken away.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsx_files::errno;
use dsx_files::folder::{Connect, Folders, Offered, EVERY_DRIVE, FILE, FOLDER, LINK, READ, WRITE};
use dsx_process::link_listener::{connect_passing, Carries, Keeper, LinkListener};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Scratch {
        // A socket's path is short on every host.
        let folder = std::env::temp_dir().join(format!("dsx-off-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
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

/// The folders of a kernel's process that `offered` gives it.
fn followed(offered: &Arc<Offered>, scratch: &Scratch) -> Folders {
    let place = scratch.place();
    let mut listener = LinkListener::bind(&place, Carries::Bytes, None).unwrap();
    let offered = Arc::clone(offered);
    std::thread::spawn(move || {
        while let Ok(connection) = listener.accept_passing() {
            let offered = Arc::clone(&offered);
            std::thread::spawn(move || offered.serve(connection));
        }
    });
    let folders = Folders::new(&[]).unwrap();
    folders
        .follow(Connect::new(move || connect_passing(&place, Keeper::User)))
        .unwrap();
    folders
}

#[test]
fn x_fr21_a_folder_comes_and_goes_while_the_kernel_runs() {
    let scratch = Scratch::new("live");
    let work = scratch.0.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("a.txt"), "the host's").unwrap();
    let offered = Arc::new(Offered::new());
    offered.add("first", &work).unwrap();
    let folders = followed(&offered, &scratch);

    // One that was there already, and one that comes now.
    let first = folders.find("first").unwrap();
    assert_eq!(folders.find("work"), Err(errno::ENOENT));
    offered.add("work", &work).unwrap();
    let shared = folders.find("work").unwrap();
    assert_ne!(first, shared);

    let mut bytes = [0; 32];
    let (open, about) = folders.open(shared, b"/a.txt", READ | WRITE).unwrap();
    assert_eq!(about.size, 10);
    assert_eq!(folders.read(open, 0, &mut bytes), Ok(10));
    assert_eq!(&bytes[..10], b"the host's");
    assert_eq!(folders.write(open, 0, b"The"), Ok(3));
    folders.resize(open, 3).unwrap();
    assert_eq!(std::fs::read(work.join("a.txt")).unwrap(), b"The");
    folders.make(shared, b"/b.txt", FILE).unwrap();
    folders.rename(shared, b"/b.txt", b"/c.txt", true).unwrap();
    assert!(work.join("c.txt").exists());
    assert_eq!(folders.look(shared, b"/b.txt"), Err(errno::ENOENT));
    assert_eq!(folders.look(shared, b"/../a.txt"), Err(errno::ENOENT));

    // Taken away: neither the folder nor the file that was open in it is reached.
    assert!(offered.remove("work"));
    assert_eq!(folders.find("work"), Err(errno::ENOENT));
    assert_eq!(folders.look(shared, b"/a.txt"), Err(errno::EIO));
    assert_eq!(folders.open(shared, b"/a.txt", READ), Err(errno::EIO));
    assert_eq!(folders.read(open, 0, &mut bytes), Err(errno::EIO));
    assert_eq!(folders.write(open, 0, b"x"), Err(errno::EIO));
    assert!(folders.look(first, b"/a.txt").is_ok());

    // Given again, it is another folder: the guest's old mount does not come back to life.
    offered.add("work", &work).unwrap();
    assert_ne!(folders.find("work"), Ok(shared));
    assert_eq!(folders.look(shared, b"/a.txt"), Err(errno::EIO));
}

#[test]
fn x_fr21_a_folder_the_kernel_opens_itself_comes_and_goes_too() {
    let scratch = Scratch::new("lent");
    let (work, moved) = (scratch.0.join("work"), scratch.0.join("moved"));
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("a.txt"), "the host's").unwrap();
    let offered = Arc::new(Offered::new());
    // One that was lent before the kernel started.
    offered.lend("early", &work).unwrap();
    let folders = followed(&offered, &scratch);
    assert!(folders.find("early").is_ok());

    offered.lend("work", &work).unwrap();
    let busy = std::io::ErrorKind::ResourceBusy;
    let known = offered.lend("work", &work).unwrap_err();
    assert_eq!(known.kind(), std::io::ErrorKind::AlreadyExists);
    let shared = folders.find("work").unwrap();
    // This process has the file open itself, and a folder too: nothing asks the other program.
    let (open, _) = folders.open(shared, b"/a.txt", READ | WRITE).unwrap();
    assert!(folders.open(shared, b"/../a.txt", READ).is_err());
    let (root, _) = folders.open(shared, b"/", READ).unwrap();
    assert!(folders.with_file(root, |_| Ok(())).is_ok());

    // It goes when nothing of it is open, and stays as it is before that.
    assert_eq!(offered.take_back("work").unwrap_err().kind(), busy);
    folders.close(root);
    assert_eq!(offered.take_back("work").unwrap_err().kind(), busy);
    assert_eq!(folders.write(open, 0, b"The"), Ok(3));
    folders.close(open);
    offered.take_back("early").unwrap();
    offered.take_back("work").unwrap();
    assert_eq!(folders.find("work"), Err(errno::ENOENT));
    assert_eq!(folders.look(shared, b"/a.txt"), Err(errno::EIO));
    // Nothing of it is held: the host moves it, and it comes back from there as another one.
    std::fs::rename(&work, &moved).unwrap();
    offered.lend("work", &moved).unwrap();
    assert_ne!(folders.find("work"), Ok(shared));
    // One that is not there is not lent, and its name stays free.
    assert!(offered.lend("other", &work).is_err());
    offered.lend("other", &moved).unwrap();
}

/// The names in the folder that `open` stands for, with what each is.
fn names(folders: &Folders, open: u64) -> Vec<(String, u32)> {
    let mut found: Vec<(String, u32)> = Vec::new();
    let mut bytes = vec![0; 4096];
    loop {
        let length = folders.list(open, found.len() as u64, &mut bytes).unwrap();
        if length == 0 {
            found.sort();
            return found;
        }
        let mut at = 0;
        while at < length {
            let word = |at: usize| u32::from_ne_bytes(bytes[at..at + 4].try_into().unwrap());
            let end = at + 16 + word(at + 12) as usize;
            let name = String::from_utf8(bytes[at + 16..end].to_vec()).unwrap();
            found.push((name, word(at + 8)));
            at = end.next_multiple_of(8);
        }
    }
}

#[test]
fn x_fr21_an_offered_folder_is_listed_and_synced_without_being_given() {
    let scratch = Scratch::new("list");
    let work = scratch.0.join("work");
    // More names than one message has room for.
    std::fs::create_dir_all(work.join("many")).unwrap();
    std::fs::write(work.join("a.txt"), "a").unwrap();
    let long = "x".repeat(200);
    for number in 0..1500 {
        std::fs::write(work.join("many").join(format!("{long}{number:04}")), "").unwrap();
    }
    let offered = Arc::new(Offered::new());
    offered.add("work", &work).unwrap();
    let folders = followed(&offered, &scratch);
    let shared = folders.find("work").unwrap();

    let (root, about) = folders.open(shared, b"/", READ).unwrap();
    assert_eq!(about.kind, FOLDER);
    assert_eq!(folders.about(root).unwrap().id, about.id);
    assert_eq!(
        names(&folders, root),
        [("a.txt".to_owned(), FILE), ("many".to_owned(), FOLDER)]
    );
    folders.sync(root).unwrap();
    assert!(folders.with_file(root, |_| Ok(())).is_err());
    let (many, _) = folders.open(shared, b"/many", READ).unwrap();
    let found = names(&folders, many);
    assert_eq!(found.len(), 1500);
    assert_eq!(found[7], (format!("{long}0007"), FILE));

    // Another folder of that name is not the one that was opened.
    let before = folders.open(shared, b"/many", READ).unwrap().0;
    std::fs::rename(work.join("many"), work.join("moved")).unwrap();
    std::fs::create_dir(work.join("many")).unwrap();
    assert_eq!(folders.list(before, 0, &mut [0; 4096]), Err(errno::ENOENT));
}

#[test]
fn x_fr21_links_are_made_and_read_in_an_offered_folder() {
    let scratch = Scratch::new("links");
    let work = scratch.0.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("a.txt"), "the host's").unwrap();
    let offered = Arc::new(Offered::new());
    offered.add("work", &work).unwrap();
    offered.add_to_read("read", &work).unwrap();
    let folders = followed(&offered, &scratch);
    let shared = folders.find("work").unwrap();
    folders.show_links(shared, b"/mnt").unwrap();
    let made = folders.make_link(shared, b"/link", b"a.txt").unwrap();
    assert_eq!(folders.look(shared, b"/link"), Ok(made));
    assert_eq!(folders.link_text(shared, b"/link").unwrap(), "a.txt");
    folders.link(shared, b"/a.txt", b"/b:txt").unwrap();
    assert_eq!(folders.look(shared, b"/b:txt").unwrap().links, 2);
    let (root, _) = folders.open(shared, b"/", READ).unwrap();
    let wanted = [("a.txt", FILE), ("b:txt", FILE), ("link", LINK)];
    assert_eq!(
        names(&folders, root),
        wanted.map(|(name, kind)| (name.to_owned(), kind))
    );
    folders.close(root);

    // One that is only read has its links, and gets none.
    let read = folders.find("read").unwrap();
    folders.show_links(read, b"/mnt").unwrap();
    assert_eq!(folders.link_text(read, b"/link").unwrap(), "a.txt");
    assert_eq!(
        folders.make_link(read, b"/new", b"a.txt"),
        Err(errno::EROFS)
    );
    assert_eq!(folders.link(read, b"/a.txt", b"/new"), Err(errno::EROFS));
    folders.remove(shared, b"/link", LINK).unwrap();
}

#[test]
fn x_fr21_the_drives_are_offered_as_one_folder() {
    let scratch = Scratch::new("drives");
    let offered = Arc::new(Offered::new());
    offered.add("drives", Path::new(EVERY_DRIVE)).unwrap();
    let folders = followed(&offered, &scratch);
    let drives = folders.find("drives").unwrap();
    let (open, _) = folders.open(drives, b"/", READ).unwrap();
    let mut names = vec![0; 16 << 10];
    let listed = folders.list(open, 0, &mut names).unwrap();
    // A host's own disk is a drive on Windows alone; elsewhere there may be none.
    assert!(listed > 0 || !cfg!(windows));
    assert_eq!(folders.space(drives, b"/"), Ok((0, 0)));
    assert!(folders.make(drives, b"/x", FOLDER).is_err());
}

/// A program that offers folders, for as long as this is kept.
#[cfg(unix)]
struct Offering {
    offered: Arc<Offered>,
    closer: dsx_transport::Closer,
    accepting: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl Offering {
    fn new(place: &str, offered: Offered) -> Offering {
        use dsx_transport::Listener;
        let mut listener = LinkListener::bind(place, Carries::Bytes, None).unwrap();
        let closer = listener.closer();
        let offered = Arc::new(offered);
        let serving = Arc::clone(&offered);
        let accepting = std::thread::spawn(move || {
            while let Ok(connection) = listener.accept_passing() {
                let serving = Arc::clone(&serving);
                std::thread::spawn(move || serving.serve(connection));
            }
        });
        Offering {
            offered,
            closer,
            accepting: Some(accepting),
        }
    }
}

#[cfg(unix)]
impl Drop for Offering {
    fn drop(&mut self) {
        self.closer.close();
        let _ = self.accepting.take().unwrap().join();
        self.offered.end();
    }
}

/// The kernel's process starts without the program that offers the folders, has them once that
/// says it listens, loses them with it, and has them of the next one.
#[cfg(unix)]
#[test]
fn x_fr21_the_program_that_offers_the_folders_may_come_late_and_again() {
    use dsx_kernel::links::{hear_again, listening_again};
    use std::sync::mpsc::channel;

    let scratch = Scratch::new("again");
    let work = scratch.0.join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("a.txt"), "the host's").unwrap();
    let place = scratch.place();

    let again = hear_again(&place, Keeper::User).unwrap();
    let (gone, went) = channel();
    let folders = Folders::new(&[]).unwrap();
    let connect = {
        let place = place.clone();
        Connect::new(move || connect_passing(&place, Keeper::User)).with_returns(move || {
            // Waited for only once nothing of the one before is left.
            let _ = gone.send(());
            again.wait()
        })
    };
    folders.follow(connect).unwrap();
    went.recv().unwrap();
    assert_eq!(folders.find("work"), Err(errno::ENOENT));

    let mut before = None;
    for _ in 0..2 {
        let offered = Offered::new();
        offered.add("work", &work).unwrap();
        let (followed, has) = channel();
        offered.when_followed(move || {
            let _ = followed.send(());
        });
        let offering = Offering::new(&place, offered);
        let _listens = listening_again(&place).unwrap();
        has.recv().unwrap();
        let shared = folders.find("work").unwrap();
        assert_ne!(before, Some(shared));
        let (open, _) = folders.open(shared, b"/a.txt", READ).unwrap();
        // Whoever asks late is told at once.
        let (late, told) = channel();
        offering.offered.when_followed(move || {
            let _ = late.send(());
        });
        told.try_recv().unwrap();
        drop(offering);
        went.recv().unwrap();
        assert_eq!(folders.find("work"), Err(errno::ENOENT));
        assert_eq!(folders.read(open, 0, &mut [0; 8]), Err(errno::EIO));
        before = Some(shared);
    }
}

/// A program that offers folders to one process gives nothing to another of the same user.
#[cfg(unix)]
#[test]
fn x_fr21_only_the_process_that_is_meant_is_answered() {
    let scratch = Scratch::new("meant");
    let place = scratch.place();
    let mut listener = LinkListener::bind(&place, Carries::Bytes, None).unwrap();
    let (first, second) = (
        connect_passing(&place, Keeper::User).unwrap(),
        connect_passing(&place, Keeper::User).unwrap(),
    );
    let mut asked = Vec::new();
    let taken = listener.accept_passing_of(&mut |process| {
        asked.push(process);
        asked.len() == 2
    });
    assert!(taken.is_ok());
    assert_eq!(asked, [std::process::id(); 2]);
    drop((first, second));
}
