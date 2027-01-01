//! A container on Windows: an app container with the capabilities that let a program reach the
//! hypervisor and the network. Without the first no program inside could make a compartment, and
//! without the others the guest's programs would reach nobody. Who of the guest may use the
//! network is for the guest's kernel to say.

#[path = "contain/guests.mingw.rs"]
pub(crate) mod guests;
#[path = "contain/open.mingw.rs"]
mod open;
#[path = "contain/reach.mingw.rs"]
mod reach;
#[path = "contain/uses.mingw.rs"]
mod uses;

use self::guests::Whose;
use super::{Start, Use};
use crate::above::host::{Above, Handed};
use crate::child::{pipe, Attributes, Child};
use crate::pipe::Allowed;
use crate::tie::host::Tie;
use dsx_base::user::{current_user_sid, text_of_sid, token_user_sid, user_token, OwnedHandle};
use std::ffi::{c_void, OsString};
use std::fs::File;
use std::io::{Error, ErrorKind, Result};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock, PoisonError};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, ERROR_ACCESS_DENIED,
    ERROR_ALREADY_EXISTS, ERROR_SUCCESS, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW,
    GRANT_ACCESS, REVOKE_ACCESS, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
    DeriveCapabilitySidsFromName, DuplicateTokenEx, FreeSid, GetTokenInformation,
    ImpersonateLoggedOnUser, RevertToSelf, SecurityImpersonation, SetTokenInformation,
    TokenAppContainerSid, TokenPrimary, TokenSessionId, ACL, DACL_SECURITY_INFORMATION,
    INHERIT_ONLY_ACE, PSID, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT, TOKEN_ALL_ACCESS, TOKEN_APPCONTAINER_INFORMATION,
    TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, CreateProcessAsUserW, CreateProcessW, GetCurrentProcess, GetCurrentProcessId,
    GetExitCodeProcess, GetProcessId, OpenProcessToken, ReleaseMutex, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    DETACHED_PROCESS, EXTENDED_STARTUPINFO_PRESENT, INFINITE, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_PARENT_PROCESS, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
    STARTF_TITLEISAPPID, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// What a guest's kernel may use. With the microphone and the cameras, Windows asks
/// its own privacy settings each time a device is opened, as for any other program: a device the
/// user turned off for desktop apps stays off, and Windows shows that the device is in use.
/// The guest's sound, its video codecs and its sensors need no leave.
const OF_A_KERNEL: [Use; 4] = [
    Use::Compartments,
    Use::Network,
    Use::Microphone,
    Use::Cameras,
];
/// What the guest's processes may use of that: they make their compartments and the sockets, and
/// the kernel's process opens the devices.
const OF_ITS_GUESTS: [Use; 2] = [Use::Compartments, Use::Network];
/// What a program may use that asks the host for names for one of them.
const OF_THEIR_ANSWERS: [Use; 1] = [Use::Network];

/// The kinds of devices, by the numbers drivers know them by: cameras (`KSCATEGORY_VIDEO_CAMERA`),
/// and devices on USB (`GUID_DEVINTERFACE_USB_DEVICE`, and the class of WinUSB's).
const CAMERAS: GUID = GUID::from_u128(0xe5323777_f976_4f5b_9b55_b94699c46e44);
const USB: [GUID; 2] = [
    GUID::from_u128(0xa5dcbf10_6530_11d2_901f_00c04fb951ed),
    GUID::from_u128(0xdee824ef_729b_4a0e_9c14_b7117d33a817),
];

impl Use {
    /// The capabilities it takes: those named by a word, and those named by a kind of device.
    ///
    /// The cameras take both, as a packaged app's token has them. With the word alone, Windows
    /// lists the cameras and refuses to open them.
    fn capabilities(self) -> (&'static [&'static str], &'static [GUID]) {
        match self {
            Use::Compartments => (&["hypervisorPlatform"], &[]),
            Use::Network => (
                &[
                    "internetClient",
                    "internetClientServer",
                    "privateNetworkClientServer",
                ],
                &[],
            ),
            Use::Microphone => (&["microphone"], &[]),
            Use::Cameras => (&["webcam"], &[CAMERAS]),
            Use::Usb => (&[], &USB),
        }
    }
}

/// The attribute of a capability that is in force (`SE_GROUP_ENABLED`).
const ENABLED: u32 = 4;

/// What programs inside may do in a folder.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Right {
    None,
    Read,
    /// Read, for the kernel's process alone.
    ReadAlone,
    /// For the kernel's process alone too.
    Write,
}

pub(crate) use reach::Reachable;

pub(crate) struct Container {
    /// The container's identifier, freed with `FreeSid`.
    this: PSID,
    /// What programs inside may use.
    granted: Vec<Capability>,
    /// What sets the kernel's process apart, where the container is one of a guest's kernel. In any
    /// other, every program is as the next.
    kernel: Option<guests::Kernel>,
    /// Who programs inside run as, where that is not this process's user.
    user: Option<User>,
    /// What this program needs of it, beside others that run programs in the same container.
    uses: uses::Uses,
}

/// Another user, for this process's own session.
pub(crate) struct User(OwnedHandle);

impl User {
    /// The user with the SID `sid`, who is signed in to some session.
    ///
    /// A program started with their token runs in the session the token is of, and the host hands
    /// no handle to a program of another session, so it would have no input and no output. It
    /// runs in this process's session instead, where the user signing out does not end it either.
    fn signed_in(sid: &str) -> Result<Self> {
        let theirs = user_token(sid)?;
        let mut token = null_mut();
        let mut session = 0;
        // SAFETY: an open token, and out pointers that outlive the calls.
        unsafe {
            if DuplicateTokenEx(
                theirs.0,
                TOKEN_ALL_ACCESS,
                null(),
                SecurityImpersonation,
                TokenPrimary,
                &mut token,
            ) == 0
            {
                return Err(Error::last_os_error());
            }
            let token = OwnedHandle(token);
            if ProcessIdToSessionId(GetCurrentProcessId(), &mut session) == 0
                || SetTokenInformation(
                    token.0,
                    TokenSessionId,
                    (&session as *const u32).cast(),
                    size_of::<u32>() as u32,
                ) == 0
            {
                return Err(Error::last_os_error());
            }
            Ok(Self(token))
        }
    }

    /// Does `work` as the user, on this thread.
    pub(crate) fn act<T>(&self, work: impl FnOnce() -> T) -> Result<T> {
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                // SAFETY: this thread took the user's rights below.
                if unsafe { RevertToSelf() } == 0 {
                    // Going on as somebody else would give every later call the wrong rights.
                    std::process::abort();
                }
            }
        }
        // SAFETY: an open token.
        if unsafe { ImpersonateLoggedOnUser(self.0 .0) } == 0 {
            return Err(Error::last_os_error());
        }
        let _back = Back;
        Ok(work())
    }

    /// The variables programs of this user start with.
    fn environment(&self) -> Result<Environment> {
        let mut block = null_mut();
        // SAFETY: an open token and an out pointer.
        if unsafe { CreateEnvironmentBlock(&mut block, self.0 .0, 0) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(Environment(block))
    }
}

struct Environment(*mut c_void);

impl Drop for Environment {
    fn drop(&mut self) {
        // SAFETY: the host made the block for this value alone.
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

// SAFETY: both identifiers are memory this value owns and never changes.
unsafe impl Send for Container {}
// SAFETY: as above.
unsafe impl Sync for Container {}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain([0]).collect()
}

/// An error of a call that answers with an `HRESULT`.
fn failed(result: i32) -> Error {
    Error::from_raw_os_error(result)
}

/// One program at a time changes who may use a folder, for as long as this is held. The host has
/// no call that adds to a folder's list or takes from it: the list is read, changed and written
/// whole. Two kernels that start or end at once, each in a container of its own, share the folder
/// their programs are in, and one would write the list back without what the other had changed.
struct Turn(HANDLE);

/// Whom an object is open to that programs know each other by: this program's user, with or without the
/// rights of an administrator, and the host's services. What an administrator's program makes is closed by
/// itself to the same user's others, which would then have no container at all.
fn of_this_user() -> Result<Allowed> {
    // Once: it stays the same, and a thread that acts for somebody else may not ask.
    static USER: OnceLock<String> = OnceLock::new();
    let user = match USER.get() {
        Some(user) => user,
        None => {
            let user = current_user_sid()?;
            USER.get_or_init(|| user)
        }
    };
    Allowed::new(&format!("D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;{user})"))
}

impl Turn {
    fn take() -> Result<Self> {
        let name = wide("Local\\dsx.rights-to-folders".as_ref());
        let allowed = of_this_user()?;
        // SAFETY: the name ends with a zero, and the attributes outlive the call.
        let turn = unsafe { CreateMutexW(&allowed.attributes(), 0, name.as_ptr()) };
        if turn.is_null() {
            return Err(Error::last_os_error());
        }
        // SAFETY: the handle was made above. One that a program left as it ended is free too, and
        // the list it may have left is whole.
        match unsafe { WaitForSingleObject(turn, INFINITE) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(turn)),
            _ => {
                let why = Error::last_os_error();
                // SAFETY: the handle is this function's own.
                unsafe { CloseHandle(turn) };
                Err(why)
            }
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        // SAFETY: the handle is this value's own, and this thread took the turn: the value is
        // never sent to another.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

/// Where the host finds the capabilities of a list: nowhere for an empty one, since it takes the
/// address of a list with nothing in it for a mistake.
fn first_of(granted: &mut [SID_AND_ATTRIBUTES]) -> *mut SID_AND_ATTRIBUTES {
    if granted.is_empty() {
        null_mut()
    } else {
        granted.as_mut_ptr()
    }
}

/// The capabilities that `uses` take.
fn capabilities(uses: &[Use]) -> Result<Vec<Capability>> {
    (uses.iter())
        .map(|each| each.capabilities())
        .flat_map(|(names, devices)| {
            let names = names.iter().map(|name| Capability::named(name));
            names.chain(devices.iter().map(Capability::of_devices))
        })
        .collect()
}

/// `capabilities` as the host is told them.
fn listed<'a>(capabilities: impl IntoIterator<Item = &'a Capability>) -> Vec<SID_AND_ATTRIBUTES> {
    (capabilities.into_iter())
        .map(|capability| SID_AND_ATTRIBUTES {
            Sid: capability.0,
            Attributes: ENABLED,
        })
        .collect()
}

impl Container {
    pub(crate) fn open(name: &str) -> Result<Self> {
        let mut container = Self::open_with(name, &OF_A_KERNEL)?;
        container.kernel = Some(guests::Kernel::of(container.this)?);
        Ok(container)
    }

    pub(crate) fn open_with(name: &str, uses: &[Use]) -> Result<Self> {
        let granted = capabilities(uses)?;
        let uses = uses::Uses::default();
        // Before it is looked for, so that nobody has the host forget it from here on.
        uses.begin_container(&Self::identity(name)?)?;
        Ok(Self {
            this: Self::profile(name)?,
            granted,
            kernel: None,
            user: None,
            uses,
        })
    }

    pub(crate) fn open_for(name: &str, user: &str) -> Result<Self> {
        if current_user_sid()? == user {
            return Self::open(name);
        }
        let user = User::signed_in(user)?;
        // The host keeps containers for each user apart. A start finds the container among those
        // of the user who starts the program, and the program's own folders are in the one of
        // the user it runs as.
        //
        // The user has it made and nothing else: who uses it is this program, and what says so is open to
        // no user that a service runs programs for. It is said first, so that nobody has the host forget it.
        let mut container = Self::open(name)?;
        let theirs = user.act(|| Self::profile(name))??;
        // SAFETY: the identifier was made above, and nothing else holds it.
        unsafe { FreeSid(theirs) };
        container.user = Some(user);
        Ok(container)
    }

    /// The identifier of the container `name`, which this thread's user has from now on.
    fn profile(name: &str) -> Result<PSID> {
        // The host's call is not made for two callers at once: of one name, one of them fails, or
        // is told that the container is there before its folders and settings are, and a program
        // started then is not found.
        static MAKING: Mutex<()> = Mutex::new(());
        let _alone = MAKING.lock().unwrap_or_else(PoisonError::into_inner);
        let name = wide(name.as_ref());
        let mut this: PSID = null_mut();
        // SAFETY: the name ends with a zero and is given as the display name and the
        // description too; no capability is stored with the profile.
        let made = unsafe {
            CreateAppContainerProfile(
                name.as_ptr(),
                name.as_ptr(),
                name.as_ptr(),
                null(),
                0,
                &mut this,
            )
        };
        if made == (0x8007_0000u32 | ERROR_ALREADY_EXISTS) as i32 {
            // SAFETY: the name ends with a zero.
            let known =
                unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut this) };
            if known != 0 {
                return Err(failed(known));
            }
        } else if made != 0 {
            return Err(failed(made));
        }
        Ok(this)
    }

    /// Whom programs inside run as, for another thread to act as, where that is not this
    /// process's user.
    pub(crate) fn acting(&self) -> Result<Option<User>> {
        let Some(user) = &self.user else {
            return Ok(None);
        };
        let mut token = null_mut();
        // SAFETY: an open token of this process, and the copy is owned by what is returned.
        unsafe {
            if DuplicateHandle(
                GetCurrentProcess(),
                user.0 .0,
                GetCurrentProcess(),
                &mut token,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                return Err(Error::last_os_error());
            }
        }
        Ok(Some(User(OwnedHandle(token))))
    }

    /// The container's identifier, as the host writes it.
    pub(crate) fn sid(&self) -> Result<String> {
        // SAFETY: the container's own identifier, freed only when it is dropped.
        unsafe { text_of_sid(self.this) }
    }

    /// Lets programs of the host reach sockets inside over the host's own addresses, while what is
    /// returned is kept.
    pub(crate) fn reachable(&self) -> Result<Reachable> {
        Reachable::open(self.this)
    }

    /// Whom programs inside run as, as the host writes a user's identifier.
    pub(crate) fn user(&self) -> Result<String> {
        match &self.user {
            Some(user) => token_user_sid(&user.0),
            None => current_user_sid(),
        }
    }

    pub(crate) fn identity(name: &str) -> Result<String> {
        let name = wide(name.as_ref());
        let mut this: PSID = null_mut();
        // SAFETY: the name ends with a zero.
        match unsafe { DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut this) } {
            0 => {}
            result => return Err(failed(result)),
        }
        // SAFETY: the identifier was made above, nothing else holds it, and it is freed once.
        unsafe {
            let text = text_of_sid(this);
            FreeSid(this);
            text
        }
    }

    pub(crate) fn remove(name: &str) -> Result<()> {
        let name = wide(name.as_ref());
        // SAFETY: the name ends with a zero.
        match unsafe { DeleteAppContainerProfile(name.as_ptr()) } {
            0 => Ok(()),
            result => Err(failed(result)),
        }
    }

    /// [`Container::remove`], unless another program uses the container `name`, which this is.
    pub(crate) fn leave(&self, name: &str) -> Result<()> {
        (self.uses).end_container(&self.sid()?, || Self::remove(name))
    }

    /// Takes back what [`Container::admit`] gave, unless another program needs it.
    pub(crate) fn dismiss(&self, folder: &Path) -> Result<()> {
        (self.uses).end_folder(&self.sid()?, folder, || self.set(folder, Right::None))
    }

    /// The folder's list is one for all of them.
    pub(crate) fn expel(&self, folder: &Path) -> Result<()> {
        self.uses.forget_folder(folder);
        self.set(folder, Right::None)
    }

    /// The capabilities of a program that [`Container::start`] starts.
    fn own(&self) -> Vec<SID_AND_ATTRIBUTES> {
        listed((self.granted.iter()).chain(self.kernel.as_ref().map(|kernel| &kernel.own)))
    }

    /// Those of the guest processes, and of every program where there is no guest.
    fn of_guests(&self) -> Vec<SID_AND_ATTRIBUTES> {
        match &self.kernel {
            Some(kernel) => listed(&kernel.guests),
            None => self.own(),
        }
    }

    /// Whom what is for the kernel's process alone is open to: its own capability, and the container
    /// where there is no kernel.
    fn kernels(&self) -> PSID {
        self.kernel.as_ref().map_or(self.this, |it| it.own.0)
    }

    /// A token of the container with the capabilities `granted`.
    fn made(&self, mut granted: Vec<SID_AND_ATTRIBUTES>) -> Result<OwnedHandle> {
        let user = match &self.user {
            Some(user) => user.0 .0,
            None => null_mut(),
        };
        let inside = SECURITY_CAPABILITIES {
            AppContainerSid: self.this,
            Capabilities: first_of(&mut granted),
            CapabilityCount: granted.len() as u32,
            Reserved: 0,
        };
        open::made(user, &inside)
    }

    pub(crate) fn admit(&self, folder: &Path, right: Right) -> Result<()> {
        // Before the look, so that nobody takes back what is found there.
        self.uses.begin_folder(&self.sid()?, folder)?;
        self.set(folder, right)
    }

    fn set(&self, folder: &Path, right: Right) -> Result<()> {
        // Windows changes the access list of a link, and not of the folder it leads to.
        let led_to;
        let folder = match folder.symlink_metadata()?.is_symlink() {
            true => {
                led_to = folder.canonicalize()?;
                &led_to
            }
            false => folder,
        };
        // Programs installed for every user are where only an administrator changes who may read,
        // and the host lets containers read there from the start: such a folder is left alone. A
        // question that finds no answer is no reason to stop, since the entry below then decides.
        // The guest processes start from a folder that all may read, with the fewest capabilities.
        let refused = match right {
            Right::Read | Right::ReadAlone => {
                let readers = match right {
                    Right::Read => self.of_guests(),
                    _ => self.own(),
                };
                match (self.made(readers))
                    .and_then(|token| open::reads(&open::to_ask(&token)?, folder))
                {
                    Ok(None) => return Ok(()),
                    Ok(Some(refused)) => format!("{} is closed to them", refused.display()),
                    Err(why) => format!("what they may read there is not known ({why})"),
                }
            }
            Right::Write => "they may not write there yet".to_owned(),
            Right::None => {
                if !open::names(folder, self.this, false)?
                    && !open::names(folder, self.kernels(), false)?
                {
                    return Ok(());
                }
                "they are still let in there".to_owned()
            }
        };
        self.change(folder, right).map_err(|why| {
            if why.kind() != ErrorKind::PermissionDenied {
                return why;
            }
            Error::new(
                why.kind(),
                format!(
                    "this user may not change what programs in a container may do in {}, and \
                     {refused}: {why}",
                    folder.display()
                ),
            )
        })
    }

    /// The host looks at a folder's list each time a file is opened: a change holds at once.
    pub(crate) fn comes_and_goes(&self, _above: &Path) -> Result<()> {
        Ok(())
    }

    pub(crate) fn let_in_now(&self, folder: &Path) -> Result<()> {
        self.admit(folder, Right::Write)
    }

    pub(crate) fn let_out_now(&self, folder: &Path) -> Result<()> {
        self.uses.forget_folder(folder);
        Ok(())
    }

    /// Writes the access list of `folder` with `right` for the container, or for its kernel's
    /// process alone, where it has one, when that is to write.
    fn change(&self, folder: &Path, right: Right) -> Result<()> {
        let _turn = Turn::take()?;
        // Before the kernel's process had a capability of its own, every program inside was let
        // write there.
        let as_before =
            right == Right::Write && self.kernel.is_some() && open::names(folder, self.this, true)?;
        let folder = wide(folder.as_os_str());
        let mut list: *mut ACL = null_mut();
        let mut descriptor: *mut c_void = null_mut();
        // SAFETY: the path ends with a zero, and only the access list is asked for.
        let read = unsafe {
            GetNamedSecurityInfoW(
                folder.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            )
        };
        if read != ERROR_SUCCESS {
            return Err(Error::from_raw_os_error(read as i32));
        }
        // The file rights themselves, not GENERIC_*: Windows keeps an inheritable entry with
        // generic rights as two (the rights mapped for the folder, and the generic ones for what
        // is below), so the list read back never equals the one asked for and every start would
        // write it again.
        let reads = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        let below = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        let (all, kernel) = (self.this, self.kernels());
        let none = |who| guests::entry(who, reads, REVOKE_ACCESS, below);
        let let_in =
            |who, rights, inheritance| guests::entry(who, rights, GRANT_ACCESS, inheritance);
        // What is below the folder may be removed, and the folder itself not. The host asks for
        // a right both of the user and of the container, and a user who may change a folder may
        // remove what is in it by a right to each file, not by one to the folder.
        let entries = match right {
            Right::Write => &[
                none(all),
                let_in(kernel, reads | FILE_GENERIC_WRITE, below),
                let_in(kernel, DELETE, below | INHERIT_ONLY_ACE),
            ][usize::from(!as_before)..],
            Right::Read => &[let_in(all, reads, below)],
            Right::ReadAlone => &[let_in(kernel, reads, below)],
            Right::None => &[none(all), none(kernel)],
        };
        let mut changed: *mut ACL = null_mut();
        // SAFETY: as many entries are given as said, and `list` is the folder's list read above.
        let mut done =
            unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), list, &mut changed) };
        // A folder that already lets the container in as asked is not written again: writing its
        // list passes it down to every file below, which for the folder of a guest's disk is a walk
        // of all the guest's files. For the same reason a folder of the user's own is never let
        // in: a program outside opens its files (`dsx_files::folder::Offered`).
        // SAFETY: both lists are whole lists the calls above made or read, each `AclSize` long.
        if done == ERROR_SUCCESS && unsafe { same_list(list, changed) } {
            // SAFETY: both were allocated by the calls above, and `list` points into `descriptor`.
            unsafe {
                LocalFree(changed.cast());
                LocalFree(descriptor);
            }
            return Ok(());
        }
        if done == ERROR_SUCCESS {
            // SAFETY: the path ends with a zero and `changed` is the list made above.
            done = unsafe {
                SetNamedSecurityInfoW(
                    folder.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    changed,
                    null_mut(),
                )
            };
        }
        // SAFETY: both were allocated by the calls above, and `list` points into `descriptor`.
        unsafe {
            LocalFree(changed.cast());
            LocalFree(descriptor);
        }
        if done == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(Error::from_raw_os_error(done as i32))
        }
    }

    /// The kernel's process gives a guest's threads their breakpoints itself here.
    pub(crate) fn guests_run(&self, _program: &Path) -> Result<()> {
        Ok(())
    }

    pub(crate) fn start(
        &self,
        program: &Path,
        arguments: &[&str],
        streams: Option<(&File, &File)>,
    ) -> Result<Contained> {
        self.start_with(
            program,
            &Start {
                arguments,
                streams,
                ..Start::default()
            },
        )
    }

    pub(crate) fn start_with(&self, program: &Path, how: &Start) -> Result<Contained> {
        let streams = match how.streams {
            None => {
                // SAFETY: the calls only answer which handles those are.
                [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE]
                    .map(|which| unsafe { GetStdHandle(which) })
            }
            Some((input, output)) => {
                let output = output.as_raw_handle().cast();
                [input.as_raw_handle().cast(), output, output]
            }
        };
        // It runs nothing before it is tied, so that it cannot outlive this process.
        let tie = Tie::new()?;
        let (process, _) = self.begin(program, how, streams, None, Some(&tie))?;
        Ok(Contained {
            process,
            tie,
            container: self.sid()?,
        })
    }

    /// Starts `program`, which writes nowhere, as a child of `above`, if there is one, and returns
    /// it with the end of a pipe that is its input. It is tied to nothing: it ends by itself, when
    /// its input does.
    ///
    /// It has the capabilities of a guest process, which is what a child of it has that is given no
    /// token, and is closed to the guest processes itself.
    pub(crate) fn start_loose(
        &self,
        program: &Path,
        above: Option<&Above>,
    ) -> Result<(Child, File)> {
        let (input, ours) = pipe()?;
        let streams = [input.as_raw_handle().cast(), null_mut(), null_mut()];
        let (process, id) = self.begin(program, &Start::default(), streams, above, None)?;
        Ok((Child::made(process, id), ours))
    }

    /// Starts `program` with `streams` as its input and outputs, and returns its process, with
    /// every right, and its number. `streams` stand in place of those of `how`. Without a `tie` it
    /// is a program of [`Container::start_loose`], and else the kernel's process where the container
    /// has one.
    fn begin(
        &self,
        program: &Path,
        how: &Start,
        streams: [HANDLE; 3],
        above: Option<&Above>,
        tie: Option<&Tie>,
    ) -> Result<(OwnedHandle, u32)> {
        // It needs no console.
        let quiet = tie.is_none() || how.streams.is_some();
        let kernel = self.kernel.as_ref().filter(|_| tie.is_some());
        let tokens = (kernel.into_iter())
            .flat_map(|kernel| Whose::ALL.map(|whose| (kernel, whose)))
            .map(|(kernel, whose)| Ok((whose, self.token_of(kernel, whose)?)))
            .collect::<Result<Vec<_>>>()?;
        let tokens_given: Vec<_> = tokens.iter().map(|(whose, it)| (*whose, it.0)).collect();
        let own = how
            .environment
            .map(|given| block(&startable(given)))
            .transpose()?;
        // Another user's variables, where none are given.
        let theirs = match &self.user {
            Some(user) if own.is_none() => Some(user.environment()?),
            _ => None,
        };
        let variables: *const c_void = match (&own, &theirs) {
            (Some(own), _) => own.as_ptr().cast(),
            (None, Some(theirs)) => theirs.0,
            (None, None) => null(),
        };
        // SAFETY: the variables above, which are kept while they are used.
        let told =
            (!tokens.is_empty()).then(|| unsafe { guests::told(variables.cast(), &tokens_given) });
        let variables = told.as_ref().map_or(variables, |told| told.as_ptr().cast());
        // The program is the first word of its line, unless it is told another.
        let mut place = None;
        let line = match how.line {
            Some(line) => {
                place = Some(wide(program.as_os_str()));
                line.to_owned()
            }
            None => {
                let mut line = quoted(&program.to_string_lossy())?;
                for argument in how.arguments {
                    line.push(' ');
                    line.push_str(&quoted(argument)?);
                }
                line
            }
        };
        let mut line = wide(line.as_ref());
        let folder = how.folder.map(|folder| wide(folder.as_os_str()));
        let mut granted = match tie {
            Some(_) => self.own(),
            None => self.of_guests(),
        };
        let container = SECURITY_CAPABILITIES {
            AppContainerSid: self.this,
            Capabilities: first_of(&mut granted),
            CapabilityCount: granted.len() as u32,
            Reserved: 0,
        };
        let mut handed = Vec::new();
        for stream in streams {
            handed.push(match Handed::of(stream, above) {
                Ok(stream) => stream,
                // What this process has may be closed already, and its program goes without.
                Err(_) if !quiet => None,
                Err(why) => return Err(why),
            });
        }
        let given: Vec<HANDLE> = (handed.iter())
            .map(|stream| stream.as_ref().map_or(null_mut(), Handed::at))
            .collect();
        // Only handles that exist may be in the list, and an empty list is refused.
        let named: Vec<HANDLE> = (given.iter().copied())
            .filter(|handle| !handle.is_null())
            .chain(tokens_given.iter().map(|&(_, token)| token))
            .collect();
        let container = [container];
        let parent = above.map(|above| [above.handle()]);
        // The tie is a job of this process alone, so it is within the others and never around them.
        let jobs: Vec<HANDLE> = (how.jobs.iter())
            .map(|job| job.as_raw_handle().cast())
            .chain(tie.map(Tie::handle))
            .collect();
        let mut about = vec![(
            PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
            words(&container),
        )];
        let handles = [
            (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, Some(&named[..])),
            (
                PROC_THREAD_ATTRIBUTE_PARENT_PROCESS,
                parent.as_ref().map(|it| &it[..]),
            ),
            (PROC_THREAD_ATTRIBUTE_JOB_LIST, Some(&jobs[..])),
        ];
        about.extend(
            (handles.into_iter())
                .filter_map(|(which, it)| it.filter(|it| !it.is_empty()).map(|it| (which, it))),
        );
        let attributes = match kernel {
            Some(_) => Attributes::of_kernel(&about)?,
            None => Attributes::new(&about)?,
        };
        let mut start = STARTUPINFOEXW::default();
        start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        start.StartupInfo.hStdInput = given[0];
        start.StartupInfo.hStdOutput = given[1];
        start.StartupInfo.hStdError = given[2];
        start.lpAttributeList = attributes.at();
        // A program started as a user from a service would get the service's window station,
        // which the user may not open: its user32 then fails to start (0xC0000142) before it
        // runs anything. The interactive desktop of the service's session (`winsta0`) is closed to
        // users too, and the user's own is in another session. With an empty name Windows gives
        // the program a window station and a desktop of the user it runs as.
        let mut desktop = [0u16];
        if self.user.is_some() {
            start.StartupInfo.lpDesktop = desktop.as_mut_ptr();
        }
        let mut window_id = how.window_id.map(|id| wide(id.as_ref()));
        if let Some(id) = &mut window_id {
            start.StartupInfo.dwFlags |= STARTF_TITLEISAPPID;
            start.StartupInfo.lpTitle = id.as_mut_ptr();
        }
        let mut made = PROCESS_INFORMATION::default();
        let hands = i32::from(!named.is_empty());
        let mut flags = EXTENDED_STARTUPINFO_PRESENT;
        // A program told where its input and output are needs no console. Started from a
        // service, which has none, it would otherwise get a console host of its own, and every
        // program it starts would connect to that host.
        if quiet {
            flags |= DETACHED_PROCESS;
        }
        if how.before.is_some() || self.kernel.is_some() {
            flags |= CREATE_SUSPENDED;
        }
        if !variables.is_null() {
            flags |= CREATE_UNICODE_ENVIRONMENT;
        }
        let place = place.as_ref().map_or(null(), |place| place.as_ptr());
        let folder = folder.as_ref().map_or(null(), |folder| folder.as_ptr());
        // SAFETY: the line ends with a zero and may be written to, the start information is
        // the extended one the flag announces, and only the handles in its list are inherited.
        // The variables end with an empty one, and a user's token is open while it is used.
        let (started, error) = unsafe {
            let started = match &self.user {
                None => CreateProcessW(
                    place,
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    hands,
                    flags,
                    variables,
                    folder,
                    &start.StartupInfo,
                    &mut made,
                ),
                Some(user) => CreateProcessAsUserW(
                    user.0 .0,
                    place,
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    hands,
                    flags,
                    variables,
                    folder,
                    &start.StartupInfo,
                    &mut made,
                ),
            };
            (started, Error::last_os_error())
        };
        if started == 0 {
            return Err(error);
        }
        // SAFETY: both handles are this function's own and stay open until after this.
        let [process, thread] = [made.hProcess, made.hThread]
            .map(|handle| unsafe { BorrowedHandle::borrow_raw(handle.cast()) });
        let closed = match &self.kernel {
            Some(kernel) => self.close_to_guests(kernel, made.hProcess, made.hThread),
            None => Ok(()),
        };
        let begun = closed
            .and_then(|()| how.before.map_or(Ok(()), |before| before(process, thread)))
            .and_then(|()| match flags & CREATE_SUSPENDED {
                0 => Ok(()),
                // SAFETY: as above, with every right.
                _ => match unsafe { ResumeThread(made.hThread) } {
                    u32::MAX => Err(Error::last_os_error()),
                    _ => Ok(()),
                },
            });
        // SAFETY: both handles are this function's own. Nothing asks for the thread's. A process
        // that could not be made ready has run nothing.
        let process = unsafe {
            if begun.is_err() {
                TerminateProcess(made.hProcess, 1);
            }
            CloseHandle(made.hThread);
            OwnedHandle(made.hProcess)
        };
        begun?;
        Ok((process, made.dwProcessId))
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // SAFETY: the identifier is this value's own, freed the way its maker says.
        unsafe { FreeSid(self.this) };
    }
}

/// What a start is told of a container, as the words it is made of ([`Attributes::new`]).
fn words(container: &[SECURITY_CAPABILITIES; 1]) -> &[HANDLE] {
    const WORDS: usize = size_of::<SECURITY_CAPABILITIES>() / size_of::<HANDLE>();
    const { assert!(size_of::<[HANDLE; WORDS]>() == size_of::<SECURITY_CAPABILITIES>()) };
    // SAFETY: the same memory, aligned as its pointers are. Nobody here reads it as handles.
    unsafe { std::slice::from_raw_parts(container.as_ptr().cast(), WORDS) }
}

/// The identifier of a capability, freed with `LocalFree`.
struct Capability(PSID);

impl Capability {
    /// The one to use the devices of the kind `class`.
    fn of_devices(class: &GUID) -> Result<Self> {
        let text = wide(device_capability(class).as_ref());
        let mut found = null_mut();
        // SAFETY: the text ends with a zero, and the identifier is this function's to free.
        if unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut found) } == 0 {
            return Err(Error::last_os_error());
        }
        Ok(Self(found))
    }

    fn named(name: &str) -> Result<Self> {
        let name = wide(name.as_ref());
        let (mut groups, mut group_count) = (null_mut::<PSID>(), 0);
        let (mut capabilities, mut count) = (null_mut::<PSID>(), 0);
        // SAFETY: the name ends with a zero, and the four results are this function's to free.
        let derived = unsafe {
            DeriveCapabilitySidsFromName(
                name.as_ptr(),
                &mut groups,
                &mut group_count,
                &mut capabilities,
                &mut count,
            )
        };
        if derived == 0 {
            return Err(Error::last_os_error());
        }
        let mut found = null_mut();
        // SAFETY: each array holds as many identifiers as its count says, and each identifier and
        // each array was allocated for this function. The first capability is kept.
        unsafe {
            for index in 0..group_count as usize {
                LocalFree(*groups.add(index));
            }
            for index in 0..count as usize {
                if index == 0 {
                    found = *capabilities;
                } else {
                    LocalFree(*capabilities.add(index));
                }
            }
            LocalFree(groups.cast());
            LocalFree(capabilities.cast());
        }
        if found.is_null() {
            return Err(Error::new(
                ErrorKind::NotFound,
                "the host knows no such capability",
            ));
        }
        Ok(Self(found))
    }
}

/// The capability to use the devices of the kind `class`, as the host writes it: the four numbers
/// after `S-1-15-3` are the identifier's 16 bytes.
fn device_capability(class: &GUID) -> String {
    let [a, b, c, d, e, f, g, h] = class.data4;
    let numbers = [
        class.data1,
        u32::from(class.data2) | u32::from(class.data3) << 16,
        u32::from_le_bytes([a, b, c, d]),
        u32::from_le_bytes([e, f, g, h]),
    ];
    numbers.iter().fold("S-1-15-3".to_owned(), |text, number| {
        format!("{text}-{number}")
    })
}

impl Drop for Capability {
    fn drop(&mut self) {
        // SAFETY: the identifier is this value's own.
        unsafe { LocalFree(self.0) };
    }
}

/// `given` with the one variable without which the host starts no program in a container, where it is
/// not among them. What the program inside reads there is the container's own folder, which the host
/// writes in its place.
fn startable(given: &[(OsString, OsString)]) -> Vec<(OsString, OsString)> {
    const NEEDED: &str = "LOCALAPPDATA";
    let mut all = given.to_vec();
    if !given
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case(NEEDED))
    {
        all.extend(std::env::var_os(NEEDED).map(|own| (NEEDED.into(), own)));
    }
    all
}

/// `variables` as the host takes them: sorted by their names, whose case does not count, each
/// ending with a zero, and one more zero at the end.
fn block(variables: &[(OsString, OsString)]) -> Result<Vec<u16>> {
    let mut sorted = Vec::with_capacity(variables.len());
    for (name, value) in variables {
        let text = name.to_string_lossy();
        // The host's own names for the folders of its drives begin with the sign.
        let rest = text.get(1..).unwrap_or_default();
        let holds_zero = [name, value]
            .iter()
            .any(|text| text.encode_wide().any(|unit| unit == 0));
        if text.is_empty() || rest.contains('=') || holds_zero {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("{text:?} cannot be a variable"),
            ));
        }
        sorted.push((text.to_uppercase(), name, value));
    }
    sorted.sort_by(|(one, ..), (other, ..)| one.cmp(other));
    let mut block = Vec::new();
    for (_, name, value) in &sorted {
        block.extend(name.encode_wide().chain([u16::from(b'=')]));
        block.extend(value.encode_wide().chain([0]));
    }
    // With no variable at all the host still looks for two.
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// `text` as one argument of a command line.
fn quoted(text: &str) -> Result<String> {
    if text.contains(['"', '\0']) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "an argument holds a quotation mark or a zero",
        ));
    }
    // A backslash before the closing mark would take the mark for itself, so those are doubled.
    let ending = text.len() - text.trim_end_matches('\\').len();
    Ok(format!("\"{text}{}\"", "\\".repeat(ending)))
}

pub(crate) struct Contained {
    process: OwnedHandle,
    /// Its processes end with this one.
    #[allow(dead_code)]
    tie: Tie,
    /// The identifier of the container it runs in.
    container: String,
}

impl Contained {
    pub(crate) fn id(&self) -> u32 {
        // SAFETY: the handle is this value's own and open.
        unsafe { GetProcessId(self.process.0) }
    }

    /// The process, open with every right for as long as this is kept.
    pub(crate) fn handle(&self) -> HANDLE {
        self.process.0
    }

    /// Whether the open `process` runs in the container this one does. Those it starts do, also as
    /// children of another, and so does nothing else of the host's.
    pub(crate) fn holds(&self, process: HANDLE) -> Result<bool> {
        Ok(container_of(process)?.as_deref() == Some(&*self.container))
    }

    pub(crate) fn end(&self) -> Result<()> {
        // SAFETY: the handle is this value's own and open. Programs it started are tied to it.
        if unsafe { TerminateProcess(self.process.0, 1) } == 0 {
            let refused = Error::last_os_error();
            // The handle has every right, so this is what Windows says of a process that has begun to end:
            // it says so before whoever waits for the end is told, which takes until all of the process's
            // memory is gone.
            if refused.raw_os_error() != Some(ERROR_ACCESS_DENIED as i32) {
                return Err(refused);
            }
        }
        Ok(())
    }

    pub(crate) fn wait(&self) -> Result<u32> {
        let mut code = 0;
        // SAFETY: the handle is this value's own and open.
        let ended = unsafe {
            WaitForSingleObject(self.process.0, INFINITE) == WAIT_OBJECT_0
                && GetExitCodeProcess(self.process.0, &mut code) != 0
        };
        if ended {
            Ok(code)
        } else {
            Err(Error::last_os_error())
        }
    }
}

/// Whether this process runs in a container. One that cannot tell keeps to what holds in one.
pub(crate) fn contained() -> bool {
    // SAFETY: the pseudo handle of this process, which needs no closing.
    container_of(unsafe { GetCurrentProcess() }).map_or(true, |container| container.is_some())
}

/// The identifier of the container that the open `process` runs in, if it is in one.
fn container_of(process: HANDLE) -> Result<Option<String>> {
    let mut token = null_mut();
    // SAFETY: an open process and an out pointer.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(Error::last_os_error());
    }
    let token = OwnedHandle(token);
    // Room for the longest identifier after the structure, in words, so that it is aligned.
    let mut room = [0u64; 16];
    let mut length = 0;
    // SAFETY: the room is this frame's, of the length that is given.
    let told = unsafe {
        GetTokenInformation(
            token.0,
            TokenAppContainerSid,
            room.as_mut_ptr().cast(),
            size_of_val(&room) as u32,
            &mut length,
        )
    };
    if told == 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the call wrote the structure there, and what it points to is in the room.
    unsafe {
        let container = (*room.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        match container.is_null() {
            true => Ok(None),
            false => text_of_sid(container).map(Some),
        }
    }
}

/// Whether two access lists are the same, byte for byte.
///
/// # Safety
///
/// Each is null or a whole access list, `AclSize` bytes long.
unsafe fn same_list(one: *const ACL, other: *const ACL) -> bool {
    if one.is_null() || other.is_null() {
        return one == other;
    }
    // SAFETY: as the caller says.
    let (one_size, other_size) = unsafe { ((*one).AclSize, (*other).AclSize) };
    one_size == other_size
        // SAFETY: as the caller says, each is that many bytes.
        && unsafe {
            std::slice::from_raw_parts(one.cast::<u8>(), usize::from(one_size))
                == std::slice::from_raw_parts(other.cast::<u8>(), usize::from(other_size))
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::{GetTokenInformation, TokenCapabilities, TOKEN_GROUPS};

    #[test]
    fn x_fr7_the_container_may_use_the_cameras_as_a_packaged_app_may() {
        // What `webcam` is in a packaged app's token.
        assert_eq!(
            device_capability(&CAMERAS),
            "S-1-15-3-3845273463-1331427702-1186551195-1148109977"
        );
    }

    /// The capabilities that the host says programs inside have.
    fn told_by_the_host(container: &Container) -> Vec<String> {
        let token = container.made(container.own()).unwrap();
        let mut needed = 0;
        // SAFETY: a size query, and then a read into room of that size, aligned for the structure,
        // whose list is as long as it says.
        unsafe {
            GetTokenInformation(token.0, TokenCapabilities, null_mut(), 0, &mut needed);
            let mut room = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
            let read = GetTokenInformation(
                token.0,
                TokenCapabilities,
                room.as_mut_ptr().cast(),
                needed,
                &mut needed,
            );
            assert_ne!(read, 0, "{}", Error::last_os_error());
            let all = room.as_ptr().cast::<TOKEN_GROUPS>();
            let first = (&raw const (*all).Groups).cast::<SID_AND_ATTRIBUTES>();
            let each = (0..(*all).GroupCount as usize).map(|at| *first.add(at));
            let mut each: Vec<_> = each
                .inspect(|one| assert_eq!(one.Attributes & ENABLED, ENABLED))
                .map(|one| text_of_sid(one.Sid).unwrap())
                .collect();
            each.sort();
            each
        }
    }

    /// A guest's kernel has what it had before a container could be opened with less: these, each
    /// written out, and no other that Windows knows. The one beside them is named after the container
    /// and opens only what this program says that it does.
    #[test]
    fn x_nfr3_a_guests_kernel_has_the_same_capabilities_as_ever() {
        let named = |name: &str| {
            let one = Capability::named(name).unwrap();
            // SAFETY: the capability's own identifier.
            unsafe { text_of_sid(one.0) }.unwrap()
        };
        let mut expected: Vec<String> = [
            "hypervisorPlatform",
            "internetClient",
            "internetClientServer",
            "privateNetworkClientServer",
            "microphone",
            "webcam",
        ]
        .map(named)
        .into();
        expected.push("S-1-15-3-3845273463-1331427702-1186551195-1148109977".to_owned());
        expected.sort();
        let name = format!("dsx.test.kernels-uses.{}", std::process::id());
        let own = Container::open(&name).map(|container| told_by_the_host(&container));
        let user = current_user_sid().unwrap();
        let of_user =
            Container::open_for(&name, &user).map(|container| told_by_the_host(&container));
        Container::remove(&name).unwrap();
        let container = Container::identity(&name).unwrap();
        expected.push(guests::kernel_of(&container).unwrap());
        expected.sort();
        assert_eq!(own.unwrap(), expected);
        assert_eq!(of_user.unwrap(), expected);
    }

    #[test]
    fn x_nfr3_a_container_has_no_capability_it_was_not_opened_with() {
        let name = format!("dsx.test.uses.{}", std::process::id());
        let having = |uses: &[Use]| {
            let container = Container::open_with(&name, uses).unwrap();
            told_by_the_host(&container)
        };
        let none = having(&[]);
        let network = having(&[Use::Network]);
        let usb = having(&[Use::Usb]);
        Container::remove(&name).unwrap();
        assert!(none.is_empty(), "{none:?}");
        assert_eq!(network.len(), 3, "{network:?}");
        assert_eq!(usb, {
            let mut kinds = USB.each_ref().map(device_capability);
            kinds.sort();
            kinds
        });
    }

    #[test]
    fn x_nfr3_variables_are_given_as_the_host_looks_for_them() {
        let pair = |name: &str, value: &str| (OsString::from(name), OsString::from(value));
        let given = block(&[pair("b", "2"), pair("C", "3=x"), pair("A", "")]).unwrap();
        assert_eq!(String::from_utf16(&given).unwrap(), "A=\0b=2\0C=3=x\0\0");
        assert_eq!(block(&[]).unwrap(), [0, 0]);
        for refused in [pair("", "x"), pair("A=B", "x"), pair("A", "x\0B=y")] {
            assert!(block(&[refused]).is_err());
        }
    }
}
