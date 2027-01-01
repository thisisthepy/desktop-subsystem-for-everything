//! Which app each sound of a kernel's guest is of. The sound server of each system there says what its
//! streams are; the kernel's process, which plays them, is told of all of them together, and the
//! volume the user gives an app in the host's mixer goes to the distribution the app is of.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use dsx_base::sandbox;
use dsx_hal::app_audio::{checked_streams, serve_player, AppAudioHub, AppStream, VolumeChange};
use dsx_process::devices::app_name as is_app_name;
use dsx_protocol::control::{envelope, Envelope, Role};
use dsx_protocol::handshake::{host_accept_open, local_hello};
use dsx_transport::{Connection, FrameSender};

use super::{is_sandbox, lock, say, BUILD};
use crate::kernel::GUEST_NAME;

/// How long a sound server may take over the first exchange.
const OPENING: Duration = Duration::from_secs(10);

/// One distribution's sound server.
struct Server {
    sender: Box<dyn FrameSender>,
    streams: Vec<AppStream>,
}

#[derive(Default)]
struct Known {
    servers: BTreeMap<u64, Server>,
    next: u64,
    hub: AppAudioHub,
}

impl Known {
    fn apply(&mut self) {
        let all = self.servers.values().flat_map(|one| one.streams.clone());
        let all = all.collect();
        self.hub.apply(all);
    }
}

/// What the systems of one kernel play.
#[derive(Default)]
pub struct Sound(Mutex<Known>);

impl Sound {
    /// One distribution's sound server, until it ends.
    pub fn serve_guest(&self, mut connection: Box<dyn Connection>) {
        let local = local_hello(Role::Host, BUILD);
        if let Err(why) = host_accept_open(&mut *connection, &local, Role::GuestAudio, OPENING) {
            return say(&format!("a sound server is turned away: {why}"));
        }
        let Some(sender) = connection.try_clone_sender() else {
            return say("a sound server's connection is of one way");
        };
        let number = {
            let mut known = lock(&self.0);
            known.next += 1;
            let (number, streams) = (known.next, Vec::new());
            known.servers.insert(number, Server { sender, streams });
            number
        };
        while let Ok(frame) = connection.recv(None) {
            let Ok(Envelope { body }) = dsx_protocol::decode(&frame) else {
                say("a sound server's message cannot be read");
                break;
            };
            if let Some(envelope::Body::AppAudio(list)) = body {
                let streams = named(checked_streams(list, is_app_name), is_sandbox());
                let mut known = lock(&self.0);
                if let Some(server) = known.servers.get_mut(&number) {
                    server.streams = streams;
                }
                known.apply();
            }
        }
        let mut known = lock(&self.0);
        known.servers.remove(&number);
        known.apply();
    }

    /// The kernel's process, which plays the sound. The apps' icons are in the folder `state`.
    pub fn serve_player(&self, connection: Box<dyn Connection>, state: &Path) {
        let watch = lock(&self.0).hub.watch();
        let state = state.to_owned();
        let icon = move |package: &str, _: &str| super::menu::host::mixer_icon(&state, package);
        let set = |change: &VolumeChange| self.set(change);
        serve_player(connection, BUILD, watch, is_app_name, &icon, &set, &say);
    }

    /// The user set an app's volume in the host's mixer.
    fn set(&self, change: &VolumeChange) {
        let frame = dsx_protocol::encode(&Envelope {
            body: Some(envelope::Body::SetAppVolume(change.to_control())),
        });
        let mut known = lock(&self.0);
        for server in known.servers.values_mut() {
            let plays = |stream: &AppStream| stream.package_name == change.package_name;
            if server.streams.iter().any(plays) && server.sender.send(&frame).is_err() {
                say("a volume did not reach the guest, whose sound server is going");
            }
        }
    }

    /// The guest is gone.
    pub fn over(&self) {
        *lock(&self.0) = Known::default();
    }
}

/// The streams with the names the host shows their apps by.
fn named(mut streams: Vec<AppStream>, sandbox: bool) -> Vec<AppStream> {
    for stream in &mut streams {
        if !stream.app_label.is_empty() {
            stream.app_label = sandbox::app_name(&stream.app_label, sandbox);
        }
    }
    streams
}

/// What the kernel's process is told to play the sound as: DSL's name, where it hears of the
/// apps, and where their icons are.
pub fn arguments(state: &Path, player: &str) -> Vec<String> {
    let mut arguments = vec!["--app-audio".to_owned(), player.to_owned()];
    let mut add = |name: &str, value: String| arguments.extend([name.to_owned(), value]);
    if cfg!(target_os = "macos") {
        add("--product-name", GUEST_NAME.into());
    } else {
        add("--sound-name", GUEST_NAME.into());
        add("--sound-identity", GUEST_NAME.into());
    }
    if cfg!(target_os = "linux") {
        add("--product-name", GUEST_NAME.into());
        add(
            "--app-prefix",
            dsl_integration_protocol::DESKTOP_PREFIX.into(),
        );
    }
    if let Some(icons) = super::menu::host::sound_icons(state) {
        // The kernel's process is let into the folder, which so has to be there.
        if std::fs::create_dir_all(&icons).is_ok() {
            add("--app-programs", icons.display().to_string());
        }
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr12_a_sandboxs_sound_says_so_in_the_mixer() {
        let stream = AppStream {
            stream: "a 1".into(),
            package_name: "a.org.x".into(),
            app_label: "Music".into(),
            volume: 1.0,
            muted: false,
            icon: String::new(),
        };
        let shown = named(vec![stream, AppStream::unknown("a 2")], true);
        assert_eq!(shown[0].app_label, "Music (Sandbox)");
        assert_eq!(shown[1].app_label, "");
    }
}
