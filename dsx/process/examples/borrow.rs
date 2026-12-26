//! Runs a command with a program of the host beside it that reads the files a guest's program lends it.
//! For the tests of what the guest's kernel lends.
//!
//!     borrow <pipe> <command> [argument...]
//!
//! While the command runs, whoever opens the named pipe `\\.\pipe\<pipe>` sends the two words of its key, and
//! hears a byte once its loans are waited for. After each loan it hears three words: how many bytes there were,
//! the sum of them all, each times one more than its place's rest by 251, and the address they were lent at. Ends
//! with the command's status.

#[cfg(windows)]
fn main() {
    let mut arguments = std::env::args_os().skip(1);
    let (Some(pipe), Some(command)) = (arguments.next(), arguments.next()) else {
        eprintln!("usage: borrow <pipe> <command> [argument...]");
        std::process::exit(64);
    };
    let place = format!(r"\\.\pipe\{}", pipe.to_string_lossy());
    let first = borrow::listen(&place, true).expect("the pipe could not be made");
    // It ends with this process.
    std::thread::spawn(move || {
        let mut pipe = first;
        loop {
            if let Err(why) = borrow::serve(&pipe, &place) {
                eprintln!("borrow: the program's loans ended: {why}");
            }
            drop(pipe);
            pipe = borrow::listen(&place, true).expect("the pipe could not be made again");
        }
    });
    let mut command = std::process::Command::new(command);
    let status = command.args(arguments).status().unwrap();
    std::process::exit(status.code().unwrap_or(1));
}

#[cfg(not(windows))]
fn main() {
    eprintln!("only a guest on Windows lends programs of the host its files");
}

#[cfg(windows)]
mod borrow {
    use dsx_files::lent_file::{BorrowedFile, LentFile};
    use dsx_process::pipe::{Allowed, Pipe, Under};
    use std::io::{Error, Read, Result, Write};
    use std::os::windows::io::{AsHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

    /// Its owner, and any program in a container.
    const WHO: &str = "D:P(A;;GA;;;OW)(A;;GRGW;;;AC)";
    const ROOM: usize = 64 << 10;

    #[repr(C, align(4096))]
    struct Room([u8; ROOM]);

    pub fn listen(place: &str, first: bool) -> Result<Pipe> {
        Pipe::listen(place, Some(&Allowed::new(WHO)?), first, 4096)
    }

    fn word(mut from: impl Read) -> Result<u64> {
        let mut word = [0; 8];
        from.read_exact(&mut word)?;
        Ok(u64::from_le_bytes(word))
    }

    pub fn serve(pipe: &Pipe, place: &str) -> Result<()> {
        Under::connect(pipe)?.finish()?;
        let key = [word(pipe)?, word(pipe)?];
        let place = format!("{place}.{:016x}{:016x}", key[0], key[1]);
        let mut next = listen(&place, true)?;
        (&*pipe).write_all(&[1])?;
        loop {
            Under::connect(&next)?.finish()?;
            // The next is waited for before this one is told of.
            let loan = std::mem::replace(&mut next, listen(&place, false)?);
            let lent = LentFile::read(&mut &loan)?;
            let (count, sum) = read(&lent, loan.client()?)?;
            // The kernel hears that the file is let go of.
            drop(loan);
            for word in [count, sum, lent.address] {
                (&*pipe).write_all(&word.to_le_bytes())?;
            }
        }
    }

    fn read(lent: &LentFile, lender: u32) -> Result<(u64, u64)> {
        // SAFETY: a number, and what is opened is this function's own.
        let lender = unsafe {
            let handle = OpenProcess(PROCESS_DUP_HANDLE, 0, lender);
            if handle.is_null() {
                return Err(Error::last_os_error());
            }
            OwnedHandle::from_raw_handle(handle.cast())
        };
        let mut file = BorrowedFile::new(lent, lender.as_handle(), 1)?;
        let mut room = Box::new(Room([0; ROOM]));
        let (mut at, mut sum) = (0, 0u64);
        while at < file.len() {
            // SAFETY: the room is looked at only once the read is over.
            unsafe { file.begin(0, at, room.0.as_mut_ptr(), ROOM)? };
            let (before, count) = file.end(0, at)?;
            for byte in &room.0[before..before + count] {
                sum = sum.wrapping_add(u64::from(*byte) * (at % 251 + 1));
                at += 1;
            }
            if count == 0 {
                break;
            }
        }
        Ok((at, sum))
    }
}
