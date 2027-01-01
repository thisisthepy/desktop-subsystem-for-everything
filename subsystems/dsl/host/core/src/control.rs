//! The connection of the first program of a kernel's guest, `dsl-init`, to the service: which
//! distributions are up. It is the first thing the guest does, so it also says that the kernel started.

use std::sync::Arc;

use dsl_base_protocol::types::{HostName, HostTimeZone};
use dsl_base_protocol::{check, decode, Body, LINK};
use dsx_hal::{host_name, time_zone};
use dsx_process::link_listener::{Carries, LinkListener};
use dsx_transport::{Closer, Listener};

use crate::channels::{self, Caller};
use crate::kernels::Guest;
use crate::power::Power;
use crate::session::Session;
use crate::shells::Shells;

/// Tells the guest of `kernel` the host's time zone, now and when it changes, until this is dropped.
fn tell_time_zone(shells: &Arc<Shells>, kernel: &str) -> time_zone::Follow {
    let (shells, kernel) = (Arc::clone(shells), kernel.to_owned());
    time_zone::Follow::new(move |name| {
        let names = time_zone::names(name);
        shells.tell_guest(&kernel, Body::HostTimeZone(HostTimeZone { names }));
    })
}

/// Tells the guest of `kernel` the host's name, now and when it changes, until this is dropped.
fn tell_host_name(shells: &Arc<Shells>, kernel: &str) -> host_name::Follow {
    let (shells, kernel) = (Arc::clone(shells), kernel.to_owned());
    host_name::Follow::new(move |name| {
        let name = name.unwrap_or_default().to_owned();
        shells.tell_guest(&kernel, Body::HostName(HostName { name }));
    })
}

/// The place the first program of one kernel's guest connects to, before that starts.
pub struct Control {
    listener: LinkListener,
    link: (String, String),
}

impl Control {
    /// Listens for the kernel that has `number`.
    pub fn listen(state: &std::path::Path, number: u64) -> Result<Control, String> {
        let place = channels::link_of(state, number, LINK);
        Ok(Control {
            listener: channels::bind(&place, Carries::Frames, Caller::Guest)?,
            link: (LINK.to_owned(), place),
        })
    }

    /// The name and the place of the link for the kernel's program.
    pub fn link(&self) -> (String, String) {
        self.link.clone()
    }

    /// Ends the wait for a first program that does not come any more.
    pub fn closer(&self) -> Closer {
        self.listener.closer()
    }

    /// Follows the guest on a thread that sleeps until it says something. One that is of another build is
    /// ended.
    pub fn follow(
        mut self,
        guest: Arc<Guest>,
        session: Arc<Session>,
        shells: Arc<Shells>,
        power: Arc<Power>,
    ) -> std::io::Result<()> {
        let run = move || {
            let Ok(mut first) = self.listener.accept(None) else {
                return;
            };
            let hello = first.recv(None).ok().and_then(|frame| decode(&frame).ok());
            // The guest has one first program.
            drop(self);
            let kernel = guest.kernel.as_str();
            shells.guest_is_there(kernel, first.try_clone_sender());
            let hello = match hello {
                Some(Body::Hello(hello)) => check(&hello),
                _ => Err("the guest's first program did not say what it is".to_owned()),
            };
            // Before any distribution starts, whose programs may read it once and keep it.
            let _time_zone = hello.is_ok().then(|| tell_time_zone(&shells, kernel));
            let _host_name = hello.is_ok().then(|| tell_host_name(&shells, kernel));
            match hello {
                Ok(()) => power.guest_is_there(&guest),
                Err(why) => {
                    eprintln!("dsl-hostd: {kernel}: {why}");
                    guest.refuse(why);
                }
            }
            while let Ok(frame) = first.recv(None) {
                // A guest speaks of its own systems alone.
                match decode(&frame) {
                    Ok(Body::DistributionUp(up)) if guest.has(&up.id) => {
                        session.up(&up.id);
                        power.is_up(&up.id);
                    }
                    Ok(Body::DistributionEnded(ended)) if guest.has(&ended.id) => {
                        power.ended(&ended.id, &ended.failure);
                    }
                    Ok(Body::ShellNotOpened(shell)) => {
                        shells.opened(shell.shell, Err(shell.failure));
                    }
                    Ok(Body::SettingsRead(read)) if guest.has(&read.id) => {
                        power.settings_read(read)
                    }
                    Ok(Body::MemoryUse(used)) => power.memory_use(&guest, used),
                    Ok(Body::DisksRemoved(removed)) => power.disks_removed(&guest, removed),
                    Ok(Body::DiskDone(done)) => guest.disk_done(done),
                    Ok(
                        Body::Hello(_)
                        | Body::DistributionUp(_)
                        | Body::DistributionEnded(_)
                        | Body::SettingsRead(_)
                        | Body::ShellOpened(_)
                        | Body::OpenShell(_)
                        | Body::HostIdle(_)
                        | Body::HostTimeZone(_)
                        | Body::HostName(_)
                        | Body::HostProxy(_)
                        | Body::StartDistribution(_)
                        | Body::StopDistribution(_)
                        | Body::AskMemory(_)
                        | Body::RemoveDisks(_)
                        | Body::AttachDisk(_)
                        | Body::DetachDisk(_)
                        | Body::PowerOff(_),
                    ) => {}
                    Err(why) => eprintln!("dsl-hostd: the guest's first program: {why}"),
                }
            }
            // It answers nothing more, and its kernel ends.
            guest.is_gone();
            shells.guest_is_gone(kernel);
        };
        std::thread::Builder::new()
            .name("dsl-control".into())
            .spawn(run)
            .map(drop)
    }
}
