//! The host's own log files (the service's, the window manager's, the app windows'), bounded
//! the way the guest's console log is: a file over
//! [`ROTATE_AT_BYTES`] moves to `<name>.1`, replacing the copy there, and a new file starts.
//!
//! The console log moves aside when a boot starts, but these processes run for days and the
//! window manager writes the input trace when it is on, so a log grew without end: the dev.40
//! window manager's log was larger than the 64 MiB the diagnostics keep of it. A
//! [`RotatingLog`] moves its file aside when it opens and, while it writes, each time its own
//! writes add up to the check interval.
//!
//! Several processes may write one file (every app window is a process of its own). A writer
//! whose file another process moved aside notices at its next check (the file at the path is
//! no longer the one it writes) and opens the new one.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

/// The size over which a host log moves aside. With the older copy, a log keeps up to twice
/// this, which is what the diagnostics take of each file (64 MiB).
pub const ROTATE_AT_BYTES: u64 = 32 * 1024 * 1024;

/// How much a writer writes between two looks at the file's size.
pub const CHECK_EVERY_BYTES: u64 = 256 * 1024;

/// The diagnostics' name for the older copy of a host log named `name` there, such as
/// `host/wm.1.log` for `host/wm.log`.
pub fn old_copy_name(name: &str) -> String {
    match name.strip_suffix(".log") {
        Some(stem) => format!("{stem}.1.log"),
        None => format!("{name}.1"),
    }
}

/// The one older copy of `path`: the same name with `.1` added.
pub fn old_copy_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".1");
    PathBuf::from(name)
}

/// Moves `path` to [`old_copy_path`] when it is larger than `limit` bytes, replacing the
/// copy there. Returns whether it did. A missing file is not an error.
pub fn rotate_if_large(path: &Path, limit: u64) -> io::Result<bool> {
    let size = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if size <= limit {
        return Ok(false);
    }
    let old = old_copy_path(path);
    match std::fs::remove_file(&old) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::fs::rename(path, &old)?;
    Ok(true)
}

/// A log file that one or more processes append lines to, kept under its limit.
pub struct RotatingLog {
    path: PathBuf,
    limit: u64,
    check_every: u64,
    file: Option<File>,
    /// What this writer wrote since it last looked at the size.
    unchecked: u64,
}

impl RotatingLog {
    /// Opens the log at `path` with the host logs' limit ([`ROTATE_AT_BYTES`]), making its
    /// folder, and moves it aside first when it is over the limit.
    pub fn open(path: &Path) -> io::Result<RotatingLog> {
        Self::open_with_limits(path, ROTATE_AT_BYTES, CHECK_EVERY_BYTES)
    }

    /// [`open`](Self::open) with the limit and the check interval given.
    pub fn open_with_limits(path: &Path, limit: u64, check_every: u64) -> io::Result<RotatingLog> {
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder)?;
        }
        // A file another program holds open without letting it move stays where it is; the
        // next check tries again.
        let _ = rotate_if_large(path, limit);
        let file = append(path)?;
        Ok(RotatingLog {
            path: path.to_path_buf(),
            limit,
            check_every: check_every.max(1),
            file: Some(file),
            unchecked: 0,
        })
    }

    /// The log's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends `line` and a line end, then moves the file aside when this writer's writes
    /// since the last look add up to the check interval and the file is over the limit.
    pub fn write_line(&mut self, line: &str) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(line.len() + 1);
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
        self.write(&bytes)
    }

    /// Appends `bytes` as they are, as [`write_line`](Self::write_line) does.
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            self.file = Some(append(&self.path)?);
        }
        let file = self.file.as_mut().expect("opened above");
        file.write_all(bytes)?;
        file.flush()?;
        self.unchecked += bytes.len() as u64;
        if self.unchecked >= self.check_every {
            self.unchecked = 0;
            self.keep_bounded();
        }
        Ok(())
    }

    /// Moves the file aside when it is over the limit, and follows to the file at the path
    /// when another process moved the one this writer has.
    fn keep_bounded(&mut self) {
        let on_disk = match std::fs::metadata(&self.path) {
            Ok(metadata) => Some(metadata.len()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            // Unreadable for a moment: the next check looks again.
            Err(_) => return,
        };
        let ours = self
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map(|metadata| metadata.len());
        match on_disk {
            Some(size) if size > self.limit => {
                // Closed first: a file this process holds open may not move on every system.
                self.file = None;
                let _ = rotate_if_large(&self.path, self.limit);
                self.file = append(&self.path).ok();
            }
            Some(size) if Some(size) == ours => {}
            // Another writer moved it aside (and may not have written the new one yet).
            _ => self.file = append(&self.path).ok(),
        }
    }
}

fn append(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// How much of what was written to the pipe waits for the log's file at most.
const WAITING_BYTES: usize = 1024 * 1024;

/// Takes what is written to a pipe to a program's log.
///
/// Whoever writes to the pipe never waits for the log's file: a guest's kernel writes its console
/// there. One thread only reads the pipe and another only writes the file. While the file takes
/// nothing (a disk that hangs), up to [`WAITING_BYTES`] wait for it, and what comes after them is
/// left out, which the log says at that place.
pub struct LogThread {
    ending: Arc<AtomicBool>,
    reads: thread::JoinHandle<Option<File>>,
    writes: thread::JoinHandle<()>,
}

/// What was read from the pipe and is not in the log yet.
#[derive(Default)]
struct Waiting {
    bytes: Vec<u8>,
    /// How many bytes were left out after `bytes`.
    left_out: u64,
    /// Nothing more comes.
    ended: bool,
}

#[derive(Default)]
struct Queue {
    waiting: Mutex<Waiting>,
    more: Condvar,
}

impl Queue {
    fn change(&self, change: impl FnOnce(&mut Waiting)) {
        change(&mut self.waiting.lock().unwrap_or_else(|e| e.into_inner()));
        self.more.notify_one();
    }

    fn put(&self, read: &[u8]) {
        self.change(|waiting| {
            let has_room = waiting.bytes.len() + read.len() <= WAITING_BYTES;
            if waiting.left_out == 0 && has_room {
                waiting.bytes.extend_from_slice(read);
            } else {
                waiting.left_out += read.len() as u64;
            }
        });
    }

    /// Sleeps until something waits, and takes it. `None` when nothing more comes.
    fn take(&self) -> Option<(Vec<u8>, u64)> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        while waiting.bytes.is_empty() && waiting.left_out == 0 {
            if waiting.ended {
                return None;
            }
            waiting = self.more.wait(waiting).unwrap_or_else(|e| e.into_inner());
        }
        let left_out = std::mem::take(&mut waiting.left_out);
        Some((std::mem::take(&mut waiting.bytes), left_out))
    }
}

impl LogThread {
    /// What [`LogThread::finish`] writes after the last line. No text in UTF-8 has this byte.
    const END: u8 = 0xFF;

    /// Hands `write` everything that comes out of `reader`.
    pub fn start(
        mut reader: File,
        mut write: impl FnMut(&[u8]) + Send + 'static,
    ) -> io::Result<Self> {
        let ending = Arc::new(AtomicBool::new(false));
        let queue = Arc::new(Queue::default());
        let taken = Arc::clone(&queue);
        let keep = move || {
            while let Some((bytes, left_out)) = taken.take() {
                write(&bytes);
                if left_out != 0 {
                    let note = "bytes are left out here: the log could not be written as fast";
                    write(format!("\n[{left_out} {note}]\n").as_bytes());
                }
            }
        };
        let ends = Arc::clone(&ending);
        // A pipe that cannot be read is closed, so that whoever writes to it hears that and does
        // not wait for room in it.
        let read = move || {
            let mut buffer = vec![0u8; 64 * 1024];
            let left = loop {
                let read = match reader.read(&mut buffer) {
                    Ok(0) => break None,
                    Ok(read) => &buffer[..read],
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break None,
                };
                let end = (ends.load(Ordering::SeqCst))
                    .then(|| read.iter().rposition(|&byte| byte == Self::END))
                    .flatten();
                queue.put(&read[..end.unwrap_or(read.len())]);
                if end.is_some() {
                    break Some(reader);
                }
            };
            queue.change(|waiting| waiting.ended = true);
            left
        };
        let named = |name: &str| thread::Builder::new().name(name.into());
        let reads = named("service log").spawn(read)?;
        let writes = named("service log file").spawn(keep)?;
        Ok(Self {
            ending,
            reads,
            writes,
        })
    }

    /// Returns once everything written to the pipe before is in the log. `pipe` is the end
    /// that is written to.
    ///
    /// The end is a byte of its own: Windows drops an empty write to a pipe of bytes, so
    /// the thread would never hear of one, and closing the pipe could give its handle to
    /// something else while another thread still writes a line to it.
    pub fn finish(self, pipe: &mut impl Write) {
        self.ending.store(true, Ordering::SeqCst);
        if pipe.write_all(&[Self::END]).is_err() {
            return;
        }
        // The end that is read stays open, for a thread that is writing a line right now.
        if let Ok(reader) = self.reads.join() {
            std::mem::forget(reader);
        }
        let _ = self.writes.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[cfg(windows)]
    fn file(pipe: io::PipeReader) -> File {
        std::os::windows::io::OwnedHandle::from(pipe).into()
    }
    #[cfg(unix)]
    fn file(pipe: io::PipeReader) -> File {
        std::os::fd::OwnedFd::from(pipe).into()
    }

    #[test]
    fn nfr3_the_last_lines_of_the_service_are_in_its_log_when_it_has_stopped() {
        let (reader, mut pipe) = std::io::pipe().unwrap();
        let kept = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&kept);
        let (busy, wait) = std::sync::mpsc::channel::<()>();
        let thread = LogThread::start(file(reader), move |bytes| {
            // The first line is still being written when the last is in the pipe.
            let _ = wait.recv();
            log.lock().unwrap().extend_from_slice(bytes);
        })
        .unwrap();
        pipe.write_all(b"serving\n").unwrap();
        pipe.write_all(b"stopping every user's Android\n").unwrap();
        drop(busy);
        thread.finish(&mut pipe);
        let kept = kept.lock().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&kept),
            "serving\nstopping every user's Android\n"
        );
    }

    /// Writes 4 MiB to a pipe whose log is `write`, as a kernel's console does, and gives the
    /// log's thread and the pipe once all of it is written.
    fn written(write: impl FnMut(&[u8]) + Send + 'static) -> (LogThread, io::PipeWriter) {
        let (reader, mut pipe) = io::pipe().unwrap();
        let thread = LogThread::start(file(reader), write).unwrap();
        let (done, wait) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..1024 {
                pipe.write_all(&[b'k'; 4096]).unwrap();
            }
            done.send(pipe).unwrap();
        });
        let pipe = wait.recv_timeout(Duration::from_secs(30));
        (thread, pipe.expect("the console waits for the log"))
    }

    #[test]
    fn x_nfr7_a_console_does_not_wait_for_a_disk_that_hangs() {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&kept);
        let (hangs, wait) = mpsc::channel::<()>();
        let (thread, mut pipe) = written(move |bytes| {
            let _ = wait.recv();
            log.lock().unwrap().extend_from_slice(bytes);
        });
        drop(hangs);
        thread.finish(&mut pipe);
        let kept = String::from_utf8(std::mem::take(&mut *kept.lock().unwrap())).unwrap();
        // What the file had begun with, what waited for it, and how much did not. All was written once the last of
        // it was in the pipe, so as the disk goes on there may still be a full pipe and what was just read of it,
        // which find room again.
        const PIPE: usize = 64 * 1024;
        const READ: usize = 64 * 1024;
        let said = kept.bytes().filter(|&byte| byte == b'k').count();
        let most = 2 * WAITING_BYTES + PIPE + READ;
        assert!((64 * 1024..=most).contains(&said), "{said}");
        assert!(kept.contains("bytes are left out here"));
    }

    #[test]
    fn x_nfr7_a_console_goes_on_when_the_logs_thread_is_gone() {
        let (thread, mut pipe) = written(|_| panic!("the log cannot be written"));
        thread.finish(&mut pipe);
    }
}
