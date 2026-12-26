//! One read into several places in memory, on Windows.

use std::fs::File;
use std::io::{Error, ErrorKind, IoSliceMut, Result};
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null;

use windows_sys::Win32::Foundation::{ERROR_HANDLE_EOF, ERROR_IO_PENDING};
use windows_sys::Win32::Storage::FileSystem::{ReadFileScatter, FILE_SEGMENT_ELEMENT};
use windows_sys::Win32::System::Threading::CreateEventW;
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};

/// The host's page, which each element of a read past the cache is.
const PAGE: usize = 4096;

/// Reads from byte `at` into the first of `parts`, then the next. How many bytes came: fewer than there is room
/// for where the file ends. A file `past_cache` was opened as [`super::For::ReadingDirect`], and its parts are
/// whole pages at places where pages begin.
pub(in super::super) fn read_parts(
    file: &File,
    past_cache: bool,
    at: u64,
    parts: &mut [IoSliceMut<'_>],
) -> Result<usize> {
    if past_cache {
        return scatter(file, at, parts);
    }
    let mut done = 0;
    for part in parts {
        let read = match file.seek_read(part, at + done as u64) {
            Ok(read) => read,
            // What was read already is the caller's; it meets the error when it goes on.
            Err(_) if done > 0 => break,
            Err(why) => return Err(why),
        };
        done += read;
        if read < part.len() {
            break;
        }
    }
    Ok(done)
}

fn scatter(file: &File, at: u64, parts: &mut [IoSliceMut<'_>]) -> Result<usize> {
    let wrong = || Error::from(ErrorKind::InvalidInput);
    let length: usize = parts.iter().map(|part| part.len()).sum();
    let mut pages = Vec::with_capacity(length / PAGE + 1);
    for part in parts.iter_mut() {
        if part.as_ptr() as usize % PAGE != 0 || part.len() % PAGE != 0 {
            return Err(wrong());
        }
        pages.extend(
            part.chunks_exact_mut(PAGE)
                .map(|page| FILE_SEGMENT_ELEMENT {
                    Alignment: page.as_mut_ptr() as u64,
                }),
        );
    }
    // The list ends with an empty element.
    pages.push(FILE_SEGMENT_ELEMENT { Alignment: 0 });
    let length = u32::try_from(length).map_err(|_| wrong())?;
    // SAFETY: makes an event of this call's own.
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(Error::last_os_error());
    }
    // SAFETY: made just now, and nobody else has it.
    let event = unsafe { OwnedHandle::from_raw_handle(event.cast()) };
    let mut now = OVERLAPPED {
        hEvent: event.as_raw_handle().cast(),
        ..OVERLAPPED::default()
    };
    now.Anonymous.Anonymous.Offset = at as u32;
    now.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
    let file = file.as_raw_handle().cast();
    let mut read = 0;
    // SAFETY: an open file, pages that can be written, and a list and a state that stay where they are until the
    // read is over, which is waited for whenever it began.
    let done = unsafe {
        let begun = ReadFileScatter(file, pages.as_ptr(), length, null(), &mut now) != 0
            || Error::last_os_error().raw_os_error() == Some(ERROR_IO_PENDING as i32);
        begun && GetOverlappedResult(file, &now, &mut read, 1) != 0
    };
    if done {
        return Ok(read as usize);
    }
    let why = Error::last_os_error();
    if why.raw_os_error() == Some(ERROR_HANDLE_EOF as i32) {
        return Ok(0);
    }
    Err(why)
}
