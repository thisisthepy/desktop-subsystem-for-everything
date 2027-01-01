//! What sets the kernel's process apart from the processes it starts, which run in the same
//! container: a capability of its own, and tokens for them that have less than its own.
//!
//! A guest process makes a compartment and connects to the network. What it uses beside that it
//! is handed, open. The guest's disk, its microphone and its cameras, and the pipes to the host's
//! programs are the kernel's process's, so they are open to its capability and not to the
//! container.
//!
//! Who asks the host for names for a guest process ([`crate::answers`]) has a token of its own, with the
//! network alone.
//!
//! The tokens are made by the program that starts the kernel's process: a process in a container
//! makes none with fewer capabilities itself. Windows starts a program with one for the kernel's
//! process without a privilege, since all of them were made from the same one.

use super::{capabilities, listed, wide, Capability, Container, OF_ITS_GUESTS, OF_THEIR_ANSWERS};
use dsx_base::user::{text_of_sid, OwnedHandle};
use std::ffi::c_void;
use std::io::{Error, Result};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{
    DuplicateHandle, LocalFree, ERROR_SUCCESS, GENERIC_ALL, GENERIC_EXECUTE, HANDLE,
};
use windows_sys::Win32::Security::Authorization::{
    GetSecurityInfo, SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    NO_MULTIPLE_TRUSTEE, REVOKE_ACCESS, SET_ACCESS, SE_KERNEL_OBJECT, TRUSTEE_IS_SID,
    TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, SetTokenInformation, TokenAppContainerSid, TokenDefaultDacl,
    ACL, DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSID, TOKEN_ADJUST_DEFAULT,
    TOKEN_APPCONTAINER_INFORMATION, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE,
    TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, WRITE_DAC};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcessToken, PROCESS_ALL_ACCESS, THREAD_ALL_ACCESS,
};

/// Whom the kernel's process starts, each with a token of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whose {
    /// The guest processes.
    Guests,
    /// Who asks the host for names for them.
    Answers,
}

impl Whose {
    pub(super) const ALL: [Whose; 2] = [Whose::Answers, Whose::Guests];

    /// The variable that says to the kernel's process which of its handles is the token. In a process
    /// it starts, which inherits the variable and not the handle, it means nothing.
    fn variable(self) -> &'static str {
        match self {
            Whose::Answers => "DSX_ANSWERS_TOKEN",
            Whose::Guests => "DSX_GUESTS_TOKEN",
        }
    }
}

/// What a container of a guest's kernel has beside what its programs may use.
pub(super) struct Kernel {
    /// The capability that only the kernel's process has.
    pub(super) own: Capability,
    /// Those that the guest processes have.
    pub(super) guests: Vec<Capability>,
    /// Those of who asks for names for them.
    answers: Vec<Capability>,
}

impl Kernel {
    /// That of the container `container`.
    pub(super) fn of(container: PSID) -> Result<Self> {
        Ok(Self {
            // SAFETY: the caller's own identifier.
            own: named(&unsafe { text_of_sid(container) }?)?,
            guests: capabilities(&OF_ITS_GUESTS)?,
            answers: capabilities(&OF_THEIR_ANSWERS)?,
        })
    }
}

/// The capability of the kernel's process of the container `container`, which is named after the
/// container, so that no other container's has it.
fn named(container: &str) -> Result<Capability> {
    Capability::named(&format!("dsxKernel.{container}"))
}

/// The capability of the kernel's process of the container the host writes as `container`, as the
/// host writes it where it says who may open something.
pub(crate) fn kernel_of(container: &str) -> Result<String> {
    let capability = named(container)?;
    // SAFETY: the identifier just made, which outlives the call.
    unsafe { text_of_sid(capability.0) }
}

/// One entry of an access list, for `who`.
pub(super) fn entry(who: PSID, rights: u32, mode: i32, inheritance: u32) -> EXPLICIT_ACCESS_W {
    EXPLICIT_ACCESS_W {
        grfAccessPermissions: rights,
        grfAccessMode: mode,
        grfInheritance: inheritance,
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
            ptstrName: who.cast(),
        },
    }
}

/// An access list, freed with `LocalFree`.
struct List(*mut ACL);

impl List {
    /// `list` with `entries` in it.
    ///
    /// # Safety
    ///
    /// `list` is null or a whole list, and the entries' identifiers are open.
    unsafe fn with(list: *const ACL, entries: &[EXPLICIT_ACCESS_W]) -> Result<Self> {
        let mut made = null_mut();
        // SAFETY: the caller's contract, and as many entries as said.
        match unsafe { SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), list, &mut made) } {
            ERROR_SUCCESS => Ok(Self(made)),
            error => Err(Error::from_raw_os_error(error as i32)),
        }
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: the host made the list for this value.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// Changes who may open what a process with `token` makes and says nothing of.
fn by_default(token: HANDLE, entries: &[EXPLICIT_ACCESS_W]) -> Result<()> {
    let mut length = 0;
    // SAFETY: with no room the call only says how much there has to be.
    unsafe { GetTokenInformation(token, TokenDefaultDacl, null_mut(), 0, &mut length) };
    // Words, so that it is aligned as its pointer needs.
    let mut told = vec![0usize; (length as usize).div_ceil(size_of::<usize>()).max(1)];
    // SAFETY: room of the size given. The list the answer begins with lies in it.
    unsafe {
        if GetTokenInformation(
            token,
            TokenDefaultDacl,
            told.as_mut_ptr().cast(),
            length,
            &mut length,
        ) == 0
        {
            return Err(Error::last_os_error());
        }
        let had = (*told.as_ptr().cast::<TOKEN_DEFAULT_DACL>()).DefaultDacl;
        let list = List::with(had, entries)?;
        let now = TOKEN_DEFAULT_DACL {
            DefaultDacl: list.0,
        };
        if SetTokenInformation(
            token,
            TokenDefaultDacl,
            (&raw const now).cast(),
            size_of::<TOKEN_DEFAULT_DACL>() as u32,
        ) == 0
        {
            return Err(Error::last_os_error());
        }
    }
    Ok(())
}

/// Changes who may open the process, thread or token that `object` is a handle of.
fn of_object(object: HANDLE, entries: &[EXPLICIT_ACCESS_W]) -> Result<()> {
    let mut had = null_mut();
    let mut descriptor: *mut c_void = null_mut();
    // SAFETY: an open handle, and places of this function's.
    let read = unsafe {
        GetSecurityInfo(
            object,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut had,
            null_mut(),
            &mut descriptor,
        )
    };
    if read != ERROR_SUCCESS {
        return Err(Error::from_raw_os_error(read as i32));
    }
    // SAFETY: the list read above, which lies in `descriptor`, freed once after its last use.
    let list = unsafe {
        let list = List::with(had, entries);
        LocalFree(descriptor);
        list
    }?;
    // SAFETY: an open handle and a whole list.
    match unsafe {
        SetSecurityInfo(
            object,
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list.0,
            null(),
        )
    } {
        ERROR_SUCCESS => Ok(()),
        error => Err(Error::from_raw_os_error(error as i32)),
    }
}

fn token_of(process: HANDLE, access: u32) -> Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: an open process, and a place of this function's.
    match unsafe { OpenProcessToken(process, access, &mut token) } {
        0 => Err(Error::last_os_error()),
        _ => Ok(OwnedHandle(token)),
    }
}

/// Lets the programs of this process's container ask what the token of `process`, which this one just
/// started, has in it. The process itself is one of them: Windows' DNS client
/// asks it of the token of the process it runs in, and finds no name where it may not.
///
/// This is said of the token alone. On a process or a thread the same right is one to change its
/// memory or to read its registers, so it is not among what is open by default ([`by_default`]).
pub(crate) fn let_ask(process: HANDLE) -> Result<()> {
    let_container_ask(process, own_container()?.as_ptr().cast_mut().cast())
}

fn let_container_ask(process: HANDLE, container: PSID) -> Result<()> {
    let token = token_of(process, READ_CONTROL | WRITE_DAC)?;
    let asks = entry(container, TOKEN_QUERY, GRANT_ACCESS, NO_INHERITANCE);
    of_object(token.0, &[asks])
}

/// The identifier of the container this process is in, which it is in for good.
fn own_container() -> Result<&'static [u8]> {
    static OWN: OnceLock<Vec<u8>> = OnceLock::new();
    if let Some(own) = OWN.get() {
        return Ok(own);
    }
    // SAFETY: the calls are given room of the size said, aligned for what is asked. The identifier
    // lies in that room, which is read before it goes.
    let own = unsafe {
        let token = token_of(GetCurrentProcess(), TOKEN_QUERY)?;
        let mut told = [0usize; 32];
        let (room, mut length) = (size_of_val(&told) as u32, 0);
        let into = told.as_mut_ptr().cast();
        if GetTokenInformation(token.0, TokenAppContainerSid, into, room, &mut length) == 0 {
            return Err(Error::last_os_error());
        }
        let own = (*told.as_ptr().cast::<TOKEN_APPCONTAINER_INFORMATION>()).TokenAppContainer;
        if own.is_null() {
            return Err(Error::other("this process is in no container"));
        }
        std::slice::from_raw_parts(own.cast::<u8>(), GetLengthSid(own) as usize).to_vec()
    };
    Ok(OWN.get_or_init(|| own))
}

impl Container {
    /// The token that the kernel's process starts `whose` with, which a new process may inherit.
    pub(super) fn token_of(&self, kernel: &Kernel, whose: Whose) -> Result<OwnedHandle> {
        let token = self.made(listed(match whose {
            Whose::Answers => &kernel.answers,
            Whose::Guests => &kernel.guests,
        }))?;
        // Another guest process may wait for what one makes and change nothing of it, its threads
        // among it. The kernel's process has a thread that holds one of the kernel's locks run.
        by_default(
            token.0,
            &[
                entry(self.this, GENERIC_EXECUTE, SET_ACCESS, NO_INHERITANCE),
                entry(kernel.own.0, GENERIC_ALL, SET_ACCESS, NO_INHERITANCE),
            ],
        )?;
        let mut given = null_mut();
        // SAFETY: an open token of this process, and the copy is owned by what is returned.
        let done = unsafe {
            let this = GetCurrentProcess();
            let access = TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_QUERY;
            DuplicateHandle(this, token.0, this, &mut given, access, 1, 0)
        };
        match done {
            0 => Err(Error::last_os_error()),
            _ => Ok(OwnedHandle(given)),
        }
    }

    /// Closes `process`, which runs nothing yet, its first `thread` and what it will make to the
    /// container's other programs. They are open to the capability of `kernel` instead.
    pub(super) fn close_to_guests(
        &self,
        kernel: &Kernel,
        process: HANDLE,
        thread: HANDLE,
    ) -> Result<()> {
        let kernel = kernel.own.0;
        let instead = |rights| {
            [
                entry(self.this, 0, REVOKE_ACCESS, NO_INHERITANCE),
                entry(kernel, rights, GRANT_ACCESS, NO_INHERITANCE),
            ]
        };
        of_object(process, &instead(PROCESS_ALL_ACCESS))?;
        of_object(thread, &instead(THREAD_ALL_ACCESS))?;
        let token = token_of(process, TOKEN_QUERY | TOKEN_ADJUST_DEFAULT)?;
        by_default(token.0, &instead(GENERIC_ALL))
    }
}

/// The variables of a new process, those in `block` or this process's own where it is null, and for
/// each of `tokens` the one that says which of its handles that is.
///
/// # Safety
///
/// `block` is null or variables as Windows gives them: each ends with a zero, and an empty one is
/// the last.
pub(super) unsafe fn told(block: *const u16, tokens: &[(Whose, HANDLE)]) -> Vec<u16> {
    let values = tokens
        .iter()
        .map(|&(whose, it)| (whose.variable(), (it as usize).to_string()));
    let values: Vec<_> = values.collect();
    if block.is_null() {
        let given: Vec<_> = values
            .iter()
            .map(|(which, value)| (*which, value.as_str()))
            .collect();
        return crate::child::with_variables(&given);
    }
    let mut all = Vec::new();
    let mut at = block;
    loop {
        // SAFETY: the caller's contract: `at` is where a variable begins, or the empty one.
        let variable = unsafe {
            let length = (0..).take_while(|&unit| *at.add(unit) != 0).count();
            let variable = std::slice::from_raw_parts(at, length);
            at = at.add(length + 1);
            variable
        };
        if variable.is_empty() {
            break;
        }
        all.push(String::from_utf16_lossy(variable));
    }
    // In the order of their names in capitals, as Windows keeps them.
    let name = |variable: &str| {
        // One that Windows keeps for itself begins with the sign that ends a name.
        let end = variable.char_indices().skip(1).find(|&(_, it)| it == '=');
        variable[..end.map_or(variable.len(), |(at, _)| at)].to_uppercase()
    };
    for (which, value) in values {
        all.retain(|variable| name(variable) != which);
        let place = all.partition_point(|variable| name(variable).as_str() < which);
        all.insert(place, format!("{which}={value}"));
    }
    let mut made: Vec<u16> = all.iter().flat_map(|it| wide(it.as_ref())).collect();
    made.push(0);
    made
}

/// The token to start `whose` with, which the program that started this one gave it. `None` in no
/// container, where all that is started has what this process has. A process in one that was given no
/// token starts nothing.
pub(crate) fn token_for(whose: Whose) -> Result<Option<HANDLE>> {
    static GIVEN: [OnceLock<Option<usize>>; 2] = [OnceLock::new(), OnceLock::new()];
    let given = GIVEN[whose as usize]
        .get_or_init(|| std::env::var(whose.variable()).ok()?.parse().ok())
        .map(|token| token as HANDLE);
    chosen(given, super::contained())
}

/// As [`token_for`], for a process that was `given` a token, and is `contained` in a container.
fn chosen(given: Option<HANDLE>, contained: bool) -> Result<Option<HANDLE>> {
    match (given, contained) {
        (Some(token), _) => Ok(Some(token)),
        (None, false) => Ok(None),
        (None, true) => Err(Error::other(
            "whoever started this program in its container gave it no token to start it with",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::super::open;
    use super::*;
    use crate::link_listener::{Carries, LinkListener};
    use std::io::Write;
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Security::{
        EqualSid, TokenCapabilities, GENERIC_MAPPING, PSECURITY_DESCRIPTOR, SID_AND_ATTRIBUTES,
        TOKEN_GROUPS,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_DATA, FILE_WRITE_DATA,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, GetProcessMitigationPolicy, ProcessChildProcessPolicy,
        ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy, ProcessImageLoadPolicy,
        TerminateProcess, CREATE_SUSPENDED, DETACHED_PROCESS, PROCESS_CREATE_PROCESS,
        PROCESS_DUP_HANDLE, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_VM_READ, STARTUPINFOW, THREAD_QUERY_INFORMATION, THREAD_SET_INFORMATION,
        THREAD_SUSPEND_RESUME,
    };

    /// A program of the system's that reads its input to the end.
    fn reader() -> PathBuf {
        Path::new(&std::env::var_os("SystemRoot").unwrap()).join(r"System32\sort.exe")
    }

    /// A container that is gone when the test ends, also when it fails.
    struct Made(String, Container);

    impl Made {
        fn new(name: &str) -> Self {
            let name = format!("dsx.test.{name}.{}", std::process::id());
            let container = Container::open(&name).unwrap();
            Self(name, container)
        }

        /// The tokens of the kernel's process and of a guest process, to ask with.
        fn asking(&self) -> [OwnedHandle; 2] {
            [self.1.own(), self.1.of_guests()]
                .map(|granted| open::to_ask(&self.1.made(granted).unwrap()).unwrap())
        }

        fn for_guests(&self) -> OwnedHandle {
            self.token_of(Whose::Guests)
        }

        fn token_of(&self, whose: Whose) -> OwnedHandle {
            let kernel = self.1.kernel.as_ref().unwrap();
            self.1.token_of(kernel, whose).unwrap()
        }

        /// Whether the kernel's process and a guest process may open the process or thread `object`
        /// with each of `rights`.
        fn may<const COUNT: usize>(
            &self,
            object: HANDLE,
            rights: [u32; COUNT],
        ) -> [[bool; 2]; COUNT] {
            let asking = self.asking();
            let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
            // SAFETY: an open handle, and a place of this test's.
            let read = unsafe {
                GetSecurityInfo(
                    object,
                    SE_KERNEL_OBJECT,
                    open::ASKED,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    &mut descriptor,
                )
            };
            assert_eq!(read, ERROR_SUCCESS);
            // Only rights of its own are asked for, so nothing generic is looked up.
            let none = GENERIC_MAPPING::default();
            // SAFETY: the descriptor read above, freed once after its last use.
            unsafe {
                let may = rights.map(|right| {
                    (asking.each_ref())
                        .map(|token| open::allows(token, descriptor, right, &none).unwrap())
                });
                LocalFree(descriptor);
                may
            }
        }
    }

    impl Drop for Made {
        fn drop(&mut self) {
            let _ = Container::remove(&self.0);
        }
    }

    #[test]
    fn x_fr2_a_guest_process_has_the_capabilities_it_uses_and_no_other() {
        let made = Made::new("few");
        let network = [
            "internetClient",
            "internetClientServer",
            "privateNetworkClientServer",
        ];
        has_alone(&made, Whose::Answers, &network);
        let more = [&["hypervisorPlatform"], &network[..]].concat();
        has_alone(&made, Whose::Guests, &more);
    }

    #[test]
    fn x_fr2_a_process_in_a_container_starts_none_without_the_token_for_it() {
        let token = 40 as HANDLE;
        assert_eq!(chosen(Some(token), true).unwrap(), Some(token));
        assert_eq!(chosen(None, false).unwrap(), None);
        let why = chosen(None, true).unwrap_err();
        assert!(why.to_string().contains("no token"), "{why}");
    }

    /// Looks that the token for `whose` is of the container and has the capabilities `uses`, and no other.
    fn has_alone(made: &Made, whose: Whose, uses: &[&str]) {
        let token = made.token_of(whose);
        let mut told = [0usize; 256];
        let mut length = 0;
        let mut ask = |what| {
            // SAFETY: room of the size given, aligned for what is asked.
            let done = unsafe {
                let room = size_of::<[usize; 256]>() as u32;
                GetTokenInformation(token.0, what, told.as_mut_ptr().cast(), room, &mut length)
            };
            assert_ne!(done, 0, "{}", Error::last_os_error());
            told.as_ptr()
        };
        // SAFETY: each answer is the structure asked for, in room that is kept meanwhile.
        unsafe {
            let inside = (*ask(TokenAppContainerSid).cast::<TOKEN_APPCONTAINER_INFORMATION>())
                .TokenAppContainer;
            assert_ne!(
                EqualSid(inside, made.1.this),
                0,
                "it is in another container"
            );
            let groups = ask(TokenCapabilities).cast::<TOKEN_GROUPS>();
            let has = std::slice::from_raw_parts(
                (&raw const (*groups).Groups).cast::<SID_AND_ATTRIBUTES>(),
                (*groups).GroupCount as usize,
            );
            assert_eq!(has.len(), uses.len(), "{whose:?}");
            for name in uses {
                let wanted = Capability::named(name).unwrap();
                assert!(has.iter().any(|one| EqualSid(one.Sid, wanted.0) != 0));
            }
        }
    }

    #[test]
    fn x_fr2_a_folder_let_in_for_the_kernel_is_closed_to_its_guest_processes() {
        let made = Made::new("folder");
        let [kernel, guests] = made.asking();
        let folder = std::env::temp_dir().join(&made.0);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), "file").unwrap();
        let writes = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
        let may = |token, rights| open::may(token, &folder.join("file"), rights).unwrap();
        let mut seen = Vec::new();
        // As a folder was let in before the kernel's process had a capability of its own.
        made.1.admit(&folder, super::super::Right::Read).unwrap();
        for right in [super::super::Right::Write, super::super::Right::ReadAlone] {
            made.1.admit(&folder, right).unwrap();
            seen.push([
                may(&kernel, writes),
                may(&kernel, FILE_GENERIC_READ),
                may(&guests, FILE_GENERIC_READ),
            ]);
            made.1.dismiss(&folder).unwrap();
        }
        let closed = !may(&kernel, FILE_GENERIC_READ);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(seen, [[true, true, false], [false, true, false]]);
        assert!(closed);
    }

    #[test]
    fn x_fr2_the_kernels_process_is_closed_to_its_guest_processes() {
        let made = Made::new("process");
        let (mut read, mut write) = (null_mut(), null_mut());
        // SAFETY: both ends are made for this test, which owns them.
        let (input, mut kept) = unsafe {
            assert_ne!(CreatePipe(&mut read, &mut write, null(), 0), 0);
            (
                std::fs::File::from_raw_handle(read.cast()),
                std::fs::File::from_raw_handle(write.cast()),
            )
        };
        let nowhere = std::fs::File::options().write(true).open("NUL").unwrap();
        // It reads its input to the end, which is not there yet.
        let started = made
            .1
            .start(&reader(), &[], Some((&input, &nowhere)))
            .unwrap();
        let rights = [
            PROCESS_QUERY_LIMITED_INFORMATION,
            PROCESS_VM_READ,
            PROCESS_DUP_HANDLE,
        ];
        assert_eq!(made.may(started.handle(), rights), [[true, false]; 3]);
        let _ = kept.write_all(b"a\r\n");
        drop((input, kept));
        assert_eq!(started.wait().unwrap(), 0);
    }

    #[test]
    fn x_fr2_the_kernels_process_is_refused_from_its_start_what_it_has_no_use_for() {
        let made = Made::new("limits");
        let (input, kept) = crate::child::pipe().unwrap();
        let input = std::fs::File::from(input);
        let nowhere = std::fs::File::options().write(true).open("NUL").unwrap();
        let started = made
            .1
            .start(&reader(), &[], Some((&input, &nowhere)))
            .unwrap();
        let policy = |which| {
            let mut word = 0u32;
            // SAFETY: each policy asked for is one word of flags, and the process is open.
            let told = unsafe {
                GetProcessMitigationPolicy(started.handle(), which, (&raw mut word).cast(), 4)
            };
            assert_ne!(told, 0, "{which}: {}", Error::last_os_error());
            word
        };
        assert_eq!(policy(ProcessExtensionPointDisablePolicy) & 1, 1);
        assert_eq!(policy(ProcessImageLoadPolicy) & 3, 3);
        // What it needs: it starts the guest processes and makes code of the guest's filters.
        assert_eq!(policy(ProcessChildProcessPolicy) & 1, 0);
        assert_eq!(policy(ProcessDynamicCodePolicy) & 1, 0);
        drop((input, kept));
        assert_eq!(started.wait().unwrap(), 0);
    }

    #[test]
    fn x_fr2_a_pipe_for_the_kernels_process_is_closed_to_its_guest_processes() {
        let made = Made::new("pipe");
        let place = format!(r"\\.\pipe\{}", made.0);
        let inside = made.1.sid().unwrap();
        let _listener = LinkListener::bind(&place, Carries::Frames, Some(&inside)).unwrap();
        let pipe = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&place)
            .unwrap();
        let may = made.may(
            pipe.as_raw_handle().cast(),
            [FILE_READ_DATA, FILE_WRITE_DATA],
        );
        assert_eq!(may, [[true, false]; 2]);
    }

    /// The capabilities in the token `token`.
    fn count(token: &OwnedHandle) -> u32 {
        let mut told = [0usize; 256];
        let mut length = 0;
        // SAFETY: room of the size given, aligned for what is asked.
        unsafe {
            let room = size_of_val(&told) as u32;
            let into = told.as_mut_ptr().cast();
            let done = GetTokenInformation(token.0, TokenCapabilities, into, room, &mut length);
            assert_ne!(done, 0, "{}", Error::last_os_error());
            (*told.as_ptr().cast::<TOKEN_GROUPS>()).GroupCount
        }
    }

    #[test]
    fn x_fr2_the_process_above_guest_processes_is_closed_to_them_and_has_no_more_than_they() {
        let made = Made::new("above");
        let (mut above, _input) = made.1.start_loose(&reader(), None).unwrap();
        let process: HANDLE = above.as_raw_handle().cast();
        let rights = [PROCESS_CREATE_PROCESS, PROCESS_DUP_HANDLE];
        let may = made.may(process, rights);
        let has = count(&token_of(process, TOKEN_QUERY).unwrap());
        above.kill().unwrap();
        above.wait().unwrap();
        assert_eq!(may, [[true, false]; 2]);
        assert_eq!(has, count(&made.for_guests()));
    }

    /// One that holds a lock of the kernel's, and that Windows does not run, is what others wait for.
    #[test]
    fn x_fr33_the_kernels_process_may_have_a_thread_of_a_guest_process_run_and_no_other_may() {
        let made = Made::new("thread");
        let token = made.for_guests();
        let program = wide(reader().as_os_str());
        let start = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut started = PROCESS_INFORMATION::default();
        // SAFETY: the path ends with a zero, and both handles made are this test's.
        let (process, thread) = unsafe {
            let done = CreateProcessAsUserW(
                token.0,
                program.as_ptr(),
                null_mut(),
                null(),
                null(),
                0,
                CREATE_SUSPENDED | DETACHED_PROCESS,
                null(),
                null(),
                &start,
                &mut started,
            );
            assert_ne!(done, 0, "{}", Error::last_os_error());
            (OwnedHandle(started.hProcess), OwnedHandle(started.hThread))
        };
        let rights = THREAD_SUSPEND_RESUME | THREAD_SET_INFORMATION | THREAD_QUERY_INFORMATION;
        let may = made.may(thread.0, [rights]);
        // The process may ask what its own token has, as Windows' DNS client in it does, once it is
        // let. That opens nothing of the process or its thread, where the same right is another.
        let its = token_of(process.0, TOKEN_QUERY | READ_CONTROL).unwrap();
        let asks = || made.may(its.0, [TOKEN_QUERY]);
        let before = asks();
        let_container_ask(process.0, made.1.this).unwrap();
        let after = asks();
        let still = [process.0, thread.0].map(|it| made.may(it, [TOKEN_QUERY]));
        // SAFETY: the process is this test's own, and has run nothing.
        unsafe { TerminateProcess(process.0, 1) };
        assert_eq!(may, [[true, false]]);
        assert_eq!((before, after), ([[true, false]], [[true, true]]));
        assert_eq!(still, [[[true, false]]; 2]);
    }

    #[test]
    fn x_fr2_a_container_without_a_kernel_is_as_open_to_each_program_as_it_was() {
        let name = format!("dsx.test.no-kernel.{}", std::process::id());
        let made = Made(name.clone(), Container::open_with(&name, &[]).unwrap());
        let token = open::to_ask(&made.1.made(made.1.own()).unwrap()).unwrap();
        let folder = std::env::temp_dir().join(&name);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("file"), "file").unwrap();
        made.1.admit(&folder, super::super::Right::Write).unwrap();
        let writes = FILE_GENERIC_READ | FILE_GENERIC_WRITE;
        let may = || open::may(&token, &folder.join("file"), writes).unwrap();
        let admitted = may();
        made.1.dismiss(&folder).unwrap();
        let dismissed = !may();
        std::fs::remove_dir_all(&folder).unwrap();
        assert!(admitted && dismissed);
        assert_eq!(count(&token), 0);
    }

    #[test]
    fn x_fr2_a_user_s_variables_are_kept_beside_the_one_for_the_token() {
        let block = |variables: &[&str]| -> Vec<u16> {
            (variables.iter())
                .flat_map(|it| wide(it.as_ref()))
                .chain([0])
                .collect()
        };
        let users = block(&[
            "=C:=C:\\",
            "Path=C:\\Windows",
            "dsx_guests_token=1",
            "Zed=z",
        ]);
        // SAFETY: a whole block. The handle is only written as a number.
        let made = unsafe {
            let tokens = [
                (Whose::Answers, 44 as HANDLE),
                (Whose::Guests, 40 as HANDLE),
            ];
            told(users.as_ptr(), &tokens)
        };
        assert_eq!(
            made,
            block(&[
                "=C:=C:\\",
                "DSX_ANSWERS_TOKEN=44",
                "DSX_GUESTS_TOKEN=40",
                "Path=C:\\Windows",
                "Zed=z"
            ])
        );
    }

    #[test]
    fn x_fr2_the_kernel_s_capability_is_its_own_containers() {
        let [one, other] = ["capability-one", "capability-other"].map(Made::new);
        let [one, other] = [one, other].map(|made| kernel_of(&made.1.sid().unwrap()).unwrap());
        assert_ne!(one, other);
        assert!(one.starts_with("S-1-15-3-"), "{one}");
    }
}
