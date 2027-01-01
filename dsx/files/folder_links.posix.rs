//! Links and names on a host with POSIX calls, which has them as the guest does.

use std::borrow::Cow;
use std::ffi::CString;
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::AsRawFd;
use std::path::Path;

use super::super::Place;

/// Where a link is. Its text is the guest's as it is, so none of this matters here.
pub(in super::super) struct LinkAt<'a> {
    #[expect(dead_code, reason = "a text of Windows names places of Windows")]
    pub(in super::super) path: &'a Path,
    #[expect(dead_code, reason = "a text of Windows names places of Windows")]
    pub(in super::super) place: Option<&'a std::path::PathBuf>,
    #[expect(dead_code, reason = "a text of Windows names places of Windows")]
    pub(in super::super) drives: &'a str,
}

/// How the host has the name that the guest gives, and the guest the host's.
pub(in super::super) fn name_for(name: &str) -> Cow<'_, str> {
    name.into()
}

pub(in super::super) fn name_of(name: String) -> String {
    name
}

pub(super) fn text(text: Vec<u8>) -> Result<String> {
    String::from_utf8(text).map_err(|_| ErrorKind::InvalidData.into())
}

fn said(answer: libc::c_int) -> Result<()> {
    if answer < 0 {
        return Err(Error::last_os_error());
    }
    Ok(())
}

/// Makes a link to `text` at the one name `name` in the open folder `parent`, and gives it open.
pub(in super::super) fn make_link(
    parent: &File,
    name: &str,
    text: &str,
    place: &Place,
    path: &Path,
) -> Result<File> {
    let (name, text) = (CString::new(name)?, CString::new(text)?);
    // SAFETY: an open folder, and two texts that end in zero.
    said(unsafe { libc::symlinkat(text.as_ptr(), parent.as_raw_fd(), name.as_ptr()) })?;
    let file = super::open_itself(path, super::For::Looking)?;
    if !super::is_below(&super::real_path(&file)?, &place.real) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

pub(in super::super) fn remove_link(parent: &File, name: &str) -> Result<()> {
    super::remove(parent, name, false)
}

/// Gives what is at `old_name` in one open folder the name `new_name` in the other as well. A link
/// that is there is not followed.
pub(in super::super) fn link(old: &File, old_name: &str, new: &File, new_name: &str) -> Result<()> {
    let (old_name, new_name) = (CString::new(old_name)?, CString::new(new_name)?);
    // SAFETY: two open folders and names that end in zero.
    said(unsafe {
        libc::linkat(
            old.as_raw_fd(),
            old_name.as_ptr(),
            new.as_raw_fd(),
            new_name.as_ptr(),
            0,
        )
    })
}
