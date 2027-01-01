// SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0
//! The place as a named pipe: owned by the user, open to nobody else but the container it is for,
//! and closed to other computers. The first instance is made as the first of its name, so no other
//! program has the name already.

use super::Carries;
use crate::contain::host::guests::kernel_of;
use crate::pipe::{client, connected, event, first_of, instance, raw, set, Allowed, Pipe, Under};
use crate::service_pipe::ServicePipe;
use dsx_base::user::current_user_sid;
use dsx_base::wait::{deadline_after, wait_until_deadline};
use dsx_files::folder::Passing;
use dsx_kernel::links::{open_made_by, open_own, Keeper};
use dsx_transport::stream::{FramedConnection, RawStreamConnection};
use dsx_transport::{Closer, Connection, Listener, TransportError};
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, WaitForMultipleObjects,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

/// The room the pipe keeps for bytes on their way.
const ROOM: u32 = 64 * 1024;

/// Reading from a pipe and writing to it (`FILE_GENERIC_READ | FILE_GENERIC_WRITE`), without the
/// right to serve it too (`FILE_CREATE_PIPE_INSTANCE`).
const USE_PIPE: u32 = 0x12_019b;

/// Listens at a pipe.
pub struct LinkListener {
    place: String,
    /// Who may open it.
    who: Allowed,
    carries: Carries,
    /// The instance the next program connects to. There is always one, so the name stays.
    next: Option<OwnedHandle>,
    connected: OwnedHandle,
    stop: Arc<OwnedHandle>,
}

impl LinkListener {
    /// Listens at `place` (`\\.\pipe\<name>`), which no other program may have. `inside` is the
    /// container whose kernel's process may connect too, as [`crate::contain::Container::identity`]
    /// says it. Its guest processes may not.
    pub fn bind(place: &str, carries: Carries, inside: Option<&str>) -> io::Result<LinkListener> {
        let user = current_user_sid()?;
        let mut who = format!("O:{user}D:P(A;;GA;;;{user})");
        // Of a program in a container Windows asks both: that its user may, and that its
        // container may. So this lets in no other user.
        if let Some(container) = inside {
            let kernel = kernel_of(container)?;
            who.push_str(&format!("(A;;{USE_PIPE:#x};;;{kernel})"));
        }
        Self::bind_as(place, carries, &who)
    }

    /// [`LinkListener::bind`], for those that the access list `who` lets in, as Windows writes it down.
    pub fn bind_as(place: &str, carries: Carries, who: &str) -> io::Result<LinkListener> {
        let who = Allowed::new(who)?;
        Ok(LinkListener {
            next: Some(instance(place, Some(&who), true, ROOM)?),
            place: place.to_owned(),
            who,
            carries,
            connected: event()?,
            stop: Arc::new(event()?),
        })
    }

    /// Listens at `place` for programs of the user's and of an administrator, whoever that is: one that was
    /// started with an administrator's consent gives a file there that the user may not open
    /// ([`LinkListener::accept_given`], [`give_to`]).
    pub fn bind_for_administrators(place: &str) -> io::Result<LinkListener> {
        let user = current_user_sid()?;
        let who = format!("O:{user}D:P(A;;GA;;;{user})(A;;{USE_PIPE:#x};;;BA)");
        LinkListener::bind_as(place, Carries::Bytes, &who)
    }

    /// Waits until a program is connected to `pipe`. `false` when it left already.
    fn wait(&self, pipe: &OwnedHandle, timeout: Option<Duration>) -> Result<bool, TransportError> {
        let mut woken = None;
        let came = connected(pipe, &self.connected, || {
            let waits = [raw(&self.stop), raw(&self.connected)];
            let first = wait_until_deadline(deadline_after(timeout), |millis| {
                // SAFETY: two events of this listener.
                unsafe { WaitForMultipleObjects(2, waits.as_ptr(), 0, millis) }
            });
            woken = Some(first);
            first == WAIT_OBJECT_0 + 1
        })?;
        match (woken, came) {
            (Some(WAIT_OBJECT_0), _) => Err(TransportError::Closed),
            (Some(WAIT_TIMEOUT), None | Some(false)) => Err(TransportError::Timeout),
            (_, came) => Ok(came == Some(true)),
        }
    }
}

impl LinkListener {
    /// The next program that connects.
    fn pipe(&mut self, timeout: Option<Duration>) -> Result<OwnedHandle, TransportError> {
        loop {
            let pipe = match self.next.take() {
                Some(pipe) => pipe,
                None => instance(&self.place, Some(&self.who), false, ROOM)?,
            };
            let came = self.wait(&pipe, timeout);
            if came.is_err() {
                self.next = Some(pipe);
                came?;
                continue;
            }
            // The next program finds an instance before this one is served.
            self.next = instance(&self.place, Some(&self.who), false, ROOM).ok();
            if came == Ok(true) {
                return Ok(pipe);
            }
        }
    }

    /// Waits for a program to connect, and gives the connected pipe itself and the number of the
    /// program's process, for a service that hands the pipe to another program or that serves one
    /// program alone. Windows gives a number out again once the process ended, so whoever must
    /// know the program compares it with a process it holds open.
    pub fn accept_pipe(&mut self) -> Result<(OwnedHandle, u32), TransportError> {
        loop {
            let pipe = self.pipe(None)?;
            // Nobody can be told any more of a program that left at once. The next one is waited for.
            if let Ok(client) = client(&pipe) {
                return Ok((pipe, client));
            }
        }
    }

    /// The pipe itself of the next program, which is waited for `timeout` long at most. What the program is
    /// cannot be asked of one that left already, and nothing is asked here.
    pub fn accept_pipe_within(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<OwnedHandle, TransportError> {
        self.pipe(timeout)
    }

    /// Waits for a program to connect, and gives a connection that takes open files to it.
    pub fn accept_passing(&mut self) -> Result<Passing, TransportError> {
        let (pipe, client) = self.accept_pipe()?;
        Ok(Passing::served(ServicePipe::served(pipe)?, client)?)
    }

    /// Waits for a program to connect that gives open files to this one.
    pub fn accept_given(&mut self) -> Result<Passing, TransportError> {
        let (pipe, _) = self.accept_pipe()?;
        Ok(Passing::connected(ServicePipe::served(pipe)?))
    }
}

impl Listener for LinkListener {
    fn accept(&mut self, timeout: Option<Duration>) -> Result<Box<dyn Connection>, TransportError> {
        Ok(handed(self.pipe(timeout)?, self.carries)?)
    }

    fn closer(&self) -> Closer {
        let stop = Arc::clone(&self.stop);
        Closer::new(move || set(&stop))
    }
}

/// [`LinkListener::accept_pipe`] at several places on the one thread that calls this: the place, by
/// its number in `listeners`, the pipe and the program. The closer of any of them ends it.
pub fn accept_any(
    listeners: &mut [LinkListener],
) -> Result<(usize, OwnedHandle, u32), TransportError> {
    loop {
        let mut pipes = Vec::with_capacity(listeners.len());
        for listener in listeners.iter_mut() {
            let pipe = match listener.next.take() {
                Some(pipe) => pipe,
                None => instance(&listener.place, Some(&listener.who), false, ROOM)?,
            };
            pipes.push(Pipe::new(pipe)?);
        }
        let first = {
            let waits = (pipes.iter().map(Under::connect)).collect::<io::Result<Vec<_>>>()?;
            let stops = listeners.iter().map(|listener| raw(&listener.stop));
            let events: Vec<_> = stops.chain(waits.iter().map(Under::event)).collect();
            first_of(&events)?
            // The others are waited for no longer. A program that came to one of them just then is
            // there still, which the next wait finds.
        };
        let came = first.checked_sub(listeners.len());
        let mut found = None;
        for (at, (listener, pipe)) in listeners.iter_mut().zip(pipes).enumerate() {
            if came == Some(at) {
                // The next program finds an instance before this one is served.
                listener.next = instance(&listener.place, Some(&listener.who), false, ROOM).ok();
                found = Some((at, pipe.into_handle()));
            } else {
                listener.next = Some(pipe.into_handle());
            }
        }
        let Some((at, pipe)) = found else {
            return Err(TransportError::Closed);
        };
        // One that left already is nobody.
        if let Ok(client) = client(&pipe) {
            return Ok((at, pipe, client));
        }
    }
}

/// The connection over `pipe`, which a listener connected ([`LinkListener::accept_pipe`]) in this
/// process or in the one that handed it over.
pub fn handed(pipe: OwnedHandle, carries: Carries) -> io::Result<Box<dyn Connection>> {
    let stream = ServicePipe::served(pipe)?;
    Ok(match carries {
        Carries::Frames => Box::new(FramedConnection::new(stream)),
        Carries::Bytes => Box::new(RawStreamConnection::new(stream)),
    })
}

/// Connects a program of the user to the place, which must be one of the user's own.
pub fn connect(place: &str) -> io::Result<Box<dyn Connection>> {
    connect_to(place, Keeper::User)
}

/// [`connect`], to a program that is `keeper`'s.
pub fn connect_to(place: &str, keeper: Keeper) -> io::Result<Box<dyn Connection>> {
    let pipe = open_own(place, keeper)?;
    Ok(Box::new(FramedConnection::new(ServicePipe::served(pipe)?)))
}

/// [`connect`], for a connection that brings open files, to a program that is `keeper`'s.
pub fn connect_passing(place: &str, keeper: Keeper) -> io::Result<Passing> {
    let pipe = open_own(place, keeper)?;
    Ok(Passing::connected(ServicePipe::served(pipe)?))
}

/// Connects to the place where a program of the user `user` (an `S-1-...` string) takes open files
/// ([`LinkListener::accept_given`]). `is_it` is asked first whether that one's program, by its path, is to
/// have them: whoever is asked for an administrator's consent gives them to no other.
pub fn give_to(place: &str, user: &str, is_it: impl FnOnce(&Path) -> bool) -> io::Result<Passing> {
    let pipe = open_made_by(place, user)?;
    let mut server = 0;
    // SAFETY: an open pipe, and a number that the call writes.
    if unsafe { GetNamedPipeServerProcessId(raw(&pipe), &mut server) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // Held open until the files are given in its place: no other process has the number meanwhile.
    let given = Passing::served(ServicePipe::served(pipe)?, server)?;
    match is_it(&program_of(server)?) {
        true => Ok(given),
        false => Err(io::ErrorKind::PermissionDenied.into()),
    }
}

/// The path of the program that the process `number` runs.
fn program_of(number: u32) -> io::Result<PathBuf> {
    // SAFETY: plain call; what it gives is owned here.
    let process = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, number);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        OwnedHandle::from_raw_handle(process)
    };
    let mut path = vec![0u16; 32 << 10];
    let mut length = path.len() as u32;
    // SAFETY: an open process, and room of the length given.
    let told =
        unsafe { QueryFullProcessImageNameW(raw(&process), 0, path.as_mut_ptr(), &mut length) };
    match told {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(OsString::from_wide(&path[..length as usize]).into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service_pipe::{connect as connect_service, connect_to_users};
    use windows_sys::Win32::Foundation::ERROR_INVALID_OWNER;

    fn place(what: &str) -> String {
        format!(r"\\.\pipe\dsx-keeper-{what}-{}", std::process::id())
    }

    /// Both ends are this process here, so the file that is given is this process's too.
    #[test]
    fn l_fr16_a_file_is_given_to_the_program_that_it_is_for_alone() {
        use std::io::Read;
        let place = place("given");
        let user = current_user_sid().unwrap();
        let mut listener = LinkListener::bind_for_administrators(&place).unwrap();
        let own = std::env::current_exe().unwrap();
        let taken = std::thread::spawn(move || loop {
            if let Some(given) = listener.accept_given().unwrap().receive().unwrap() {
                return given;
            }
        });
        // One that is to give nothing leaves again, and the next one is served.
        assert!(give_to(&place, &user, |_| false).is_err());
        let mut gives = give_to(&place, &user, |program| {
            program.file_name() == own.file_name()
        })
        .unwrap();
        let file = std::fs::File::open(&own).unwrap();
        gives.send(b"a file", Some(&file)).unwrap();
        let (bytes, file) = taken.join().unwrap();
        assert_eq!(bytes, b"a file");
        let mut first = [0; 2];
        file.unwrap().read_exact(&mut first).unwrap();
        assert_eq!(&first, b"MZ");
    }

    #[test]
    fn x_fr7_one_thread_listens_at_several_places() {
        let places = [place("any-0"), place("any-1"), place("any-2")];
        let mut listeners: Vec<LinkListener> = (places.iter())
            .map(|place| LinkListener::bind(place, Carries::Frames, None).unwrap())
            .collect();
        for wanted in [2, 0, 2, 1] {
            // Before the wait and while others are waited for.
            let mut ours = connect(&places[wanted]).unwrap();
            let (at, pipe, client) = accept_any(&mut listeners).unwrap();
            assert_eq!((at, client), (wanted, std::process::id()));
            let mut theirs = handed(pipe, Carries::Frames).unwrap();
            ours.send(b"here").unwrap();
            assert_eq!(theirs.recv(None).unwrap(), b"here");
        }
        // Two at once are both found.
        let _both = (connect(&places[0]).unwrap(), connect(&places[1]).unwrap());
        let mut found = [0; 2].map(|_| accept_any(&mut listeners).unwrap().0);
        found.sort();
        assert_eq!(found, [0, 1]);
        listeners[1].closer().close();
        assert_eq!(
            accept_any(&mut listeners).err(),
            Some(TransportError::Closed)
        );
    }

    fn refused(connected: io::Result<Box<dyn Connection>>) {
        let why = connected
            .err()
            .expect("the pipe was taken for the service's");
        assert_eq!(why.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn l_fr20_a_service_of_the_users_is_reached_by_who_the_user_is() {
        let place = place("user");
        let mut listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        let mut ours = connect_to_users(&place, &current_user_sid().unwrap()).unwrap();
        ours.send(b"ports").unwrap();
        let mut theirs = listener.accept(None).unwrap();
        assert_eq!(theirs.recv(None).unwrap(), b"ports");
    }

    #[test]
    fn l_fr4_a_connected_pipe_comes_with_the_process_that_connected() {
        let place = place("pipe");
        let mut listener = LinkListener::bind(&place, Carries::Bytes, None).unwrap();
        let mut ours = connect_to_users(&place, &current_user_sid().unwrap()).unwrap();
        let (pipe, client) = listener.accept_pipe().unwrap();
        assert_eq!(client, std::process::id());
        ours.send(b"window").unwrap();
        let mut theirs = handed(pipe, Carries::Frames).unwrap();
        assert_eq!(theirs.recv(None).unwrap(), b"window");
    }

    /// Whoever takes the name first has the pipe: it is not the service's for that.
    #[test]
    fn l_fr20_a_pipe_another_user_made_is_not_the_services() {
        let place = place("other");
        let user = current_user_sid().unwrap();
        // The administrators' pipe, which lets this user in. Windows lets a program with the
        // administrator's rights alone make them an owner.
        let who = Allowed::new(&format!("O:BAD:P(A;;GA;;;{user})")).unwrap();
        let _pipe = match instance(&place, Some(&who), true, ROOM) {
            Err(why) if why.raw_os_error() == Some(ERROR_INVALID_OWNER as i32) => {
                eprintln!("skipped: this user can make no pipe that another owns");
                return;
            }
            made => made.unwrap(),
        };
        refused(connect_to_users(&place, &user));
    }

    /// Each has a pipe of its own: one instance is there for one that connects.
    #[test]
    fn l_fr20_this_users_pipe_is_not_the_service_of_another_user() {
        for (what, other) in [("guest", "S-1-5-21-1-2-3-501"), ("nobody", "nobody")] {
            let place = place(what);
            let _listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
            refused(connect_to_users(&place, other));
        }
    }

    #[test]
    fn l_fr20_a_pipe_a_program_with_lower_rights_made_is_not_the_services() {
        let place = place("low");
        let user = current_user_sid().unwrap();
        // As Windows labels what a program of low integrity makes.
        let who = Allowed::new(&format!("O:{user}D:P(A;;GA;;;{user})S:(ML;;NW;;;LW)")).unwrap();
        let _pipe = instance(&place, Some(&who), true, ROOM).unwrap();
        refused(connect_to_users(&place, &user));
    }

    #[test]
    fn pr1_a_users_pipe_is_not_the_hosts_own_services() {
        let place = place("host");
        let _listener = LinkListener::bind(&place, Carries::Frames, None).unwrap();
        refused(connect_service(&place));
    }
}
