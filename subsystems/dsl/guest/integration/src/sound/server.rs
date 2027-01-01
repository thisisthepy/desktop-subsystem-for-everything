//! A server of PulseAudio's protocol whose one output is the host's speakers and whose one input
//! is the host's microphone.
//!
//! Each client has a thread that reads its messages and one that writes them, so a client that
//! does not read holds nobody up. Each stream has a thread that sleeps until there is something
//! to play or to record: while sound plays it wakes for each 10 ms of it, as a sound card's
//! interrupt would wake it, and otherwise not at all.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use dsx_base::process_states::{Said, States};
use dsx_protocol::control::AppAudioStream;
use dsx_transport::{Closer, Connection, FrameSender};
use pulseaudio::protocol as pulse;
use pulseaudio::protocol::{
    ChannelMap, ChannelVolume, Command, CommandReply, Prop, Props, PulseError, SampleSpec,
    SubscriptionEvent, SubscriptionEventFacility as Facility, SubscriptionEventType as Event,
    SubscriptionMask, Volume,
};

use super::buffer::{playback_attr, Buffer, Seek, Told};
use super::convert::{
    channel_map, decode, encode, frame_bytes, positions, silence, Mix, Resampler, HOST_RATE,
};
use super::host::{self, Playing, PIECE};
use super::stream_format;

/// The oldest and newest protocol versions spoken.
const OLDEST: u16 = 13;
const NEWEST: u16 = 35;

/// The most bytes of one message, and of one piece of sound.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// The messages that wait for a client that does not read. A client further behind is let go.
const MAX_WAITING: usize = 1024;

/// The streams of one client.
const MAX_STREAMS: usize = 64;

const SINK: u32 = 0;
const SOURCE: u32 = 0;
const SINK_NAME: &CStr = c"dsl.speakers";
const SOURCE_NAME: &CStr = c"dsl.microphone";
const DRIVER: &CStr = c"dsl";

/// Stereo, until the host says which speakers it has.
const STEREO: u32 = 0x3;

/// Makes a connection to a program of the host.
pub type Connect = fn() -> Result<Box<dyn Connection>, String>;

/// Where the host's programs are.
#[derive(Clone, Copy)]
pub struct Host {
    pub sound: Connect,
    /// Which takes the names of the apps.
    pub apps: Connect,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|held| held.into_inner())
}

/// The way to a client: what waits here is written by a thread of the client's own.
struct Out {
    queue: SyncSender<Vec<u8>>,
    socket: UnixStream,
    /// The client's process, 0 when it is not known.
    process: u32,
    version: Mutex<u16>,
}

impl Out {
    fn version(&self) -> u16 {
        *lock(&self.version)
    }

    fn send(&self, message: Vec<u8>) {
        if let Err(TrySendError::Full(_)) = self.queue.try_send(message) {
            let _ = self.socket.shutdown(Shutdown::Both);
        }
    }

    fn command(&self, command: &Command) {
        let mut message = Vec::new();
        if pulse::write_command_message(&mut message, u32::MAX, command, self.version()).is_ok() {
            self.send(message);
        }
    }

    fn reply<R: CommandReply>(&self, request: u32, reply: &R) {
        let mut message = Vec::new();
        match pulse::write_reply_message(&mut message, request, reply, self.version()) {
            Ok(()) => self.send(message),
            Err(_) => self.refuse(request, PulseError::Internal),
        }
    }

    /// The answer that has nothing in it, which an empty list is too.
    fn done(&self, request: u32) {
        let mut message = Vec::new();
        if pulse::write_ack_message(&mut message, request).is_ok() {
            self.send(message);
        }
    }

    fn refuse(&self, request: u32, why: PulseError) {
        let mut message = Vec::new();
        if pulse::write_error(&mut message, request, &why).is_ok() {
            self.send(message);
        }
    }
}

/// Programs that play the sound of others, mixed into one stream: whose it is they do not say here.
/// Apps that speak PipeWire's own protocol come through such a one ([`crate::units`]).
const MIXERS: [&str; 5] = [
    "pipewire",
    "pipewire-pulse",
    "pulseaudio",
    "jackd",
    "jackdbus",
];

/// Whose the sound of a client is: its process, or 0 when it may be anybody's.
fn whose(process: u32, name: Option<&str>) -> u32 {
    match name.map(str::trim_end) {
        Some(name) if !MIXERS.contains(&name) => process,
        _ => 0,
    }
}

/// Tells the kernel that a stream of a client plays, until what this gives is dropped: the host does not
/// put an app that is heard behind other programs while the user sees no window of it.
fn tell_heard(process: u32) -> Option<States> {
    let name = std::fs::read_to_string(format!("/proc/{process}/comm")).ok();
    let process = whose(process, name.as_deref());
    let said = States::open().and_then(|states| {
        let Some(states) = states else {
            return Ok(None);
        };
        states.say(Said::Heard, process)?;
        Ok(Some(states))
    });
    said.unwrap_or_else(|why| {
        eprintln!("dsl-integration: the kernel does not hear whose sound plays: {why}");
        None
    })
}

/// The process at the other end of `socket`, 0 when the kernel does not say.
fn process_of(socket: &UnixStream) -> u32 {
    let mut about = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: an open socket, and a structure with its length.
    let told = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut about).cast(),
            &mut length,
        )
    };
    match told {
        0 => about.pid as u32,
        _ => 0,
    }
}

struct Client {
    out: Arc<Out>,
    props: Props,
    wants: SubscriptionMask,
}

/// A volume and whether it is off.
#[derive(Clone, Copy)]
struct Level {
    volume: ChannelVolume,
    muted: bool,
}

impl Level {
    fn full(channels: u8) -> Level {
        Level {
            volume: ChannelVolume::norm(channels),
            muted: false,
        }
    }

    /// How loud channel `at` is, 1 for as it is.
    fn of(&self, at: usize) -> f32 {
        let volumes = self.volume.channels();
        match volumes.get(at).or(volumes.last()) {
            _ if self.muted => 0.0,
            Some(volume) => volume.to_linear(),
            None => 1.0,
        }
    }

    fn loudest(&self) -> f32 {
        let volumes = self.volume.channels().iter();
        volumes.map(Volume::to_linear).fold(0.0, f32::max)
    }
}

/// What both kinds of streams are.
struct About {
    index: u32,
    client: u32,
    out: Arc<Out>,
    map: ChannelMap,
}

struct OutputState {
    spec: SampleSpec,
    buffer: Buffer,
    corked: bool,
    gone: bool,
    /// What the host still has is to be dropped.
    flush: bool,
    name: CString,
    props: Props,
    level: Level,
    delay: Duration,
    since: Instant,
}

struct Output {
    about: About,
    state: Mutex<OutputState>,
    changed: Condvar,
}

struct InputState {
    spec: SampleSpec,
    corked: bool,
    gone: bool,
    name: CString,
    props: Props,
    level: Level,
    fragment: usize,
    /// Ends the recording that goes on.
    closer: Option<Closer>,
    sent: u64,
}

struct Input {
    about: About,
    state: Mutex<InputState>,
    changed: Condvar,
}

impl Input {
    /// Has the thread look at what changed: it records only while the stream is not corked.
    fn wake(&self, state: &mut InputState) {
        if state.corked || state.gone {
            if let Some(closer) = state.closer.take() {
                closer.close();
            }
        }
        self.changed.notify_all();
    }
}

struct State {
    next: u32,
    clients: BTreeMap<u32, Client>,
    outputs: BTreeMap<u32, Arc<Output>>,
    inputs: BTreeMap<u32, Arc<Input>>,
    speakers: u32,
    sink: Level,
    source: Level,
    /// Where the apps' names go, while the host takes them.
    apps: Option<Box<dyn FrameSender>>,
    naming: bool,
}

pub struct Server {
    host: Host,
    /// The distribution's name, which tells its apps and streams from another's.
    distribution: String,
    state: Mutex<State>,
}

/// The name a program goes by in the host's lists: its entry's in the start menu, for one that
/// says which that is.
fn app_id(distribution: &str, props: &Props) -> String {
    let own = [
        Prop::ApplicationId,
        Prop::ApplicationProcessBinary,
        Prop::ApplicationName,
    ]
    .iter()
    .find_map(|prop| text(props, *prop))
    .unwrap_or_else(|| "app".into());
    dsl_integration_protocol::app_name(distribution, &own)
}

fn text(props: &Props, prop: Prop) -> Option<String> {
    let text = String::from_utf8_lossy(props.get(prop)?);
    let text = text.trim_end_matches('\0');
    (!text.is_empty()).then(|| text.to_owned())
}

/// The properties of a stream, with what only its client says of itself.
fn joined(client: &Props, stream: &Props) -> Props {
    let mut all = client.clone();
    for (key, value) in stream.iter() {
        all.set_bytes(key, value);
    }
    all
}

/// How new properties go to those that are there, by the numbers the protocol has for it: all are
/// replaced, only new ones are added, or each new one replaces what was there.
const SET: u32 = 0;
const MERGE: u32 = 1;
const REPLACE: u32 = 2;

fn update(props: &mut Props, mode: u32, new: Props) {
    if mode == SET {
        *props = Props::new();
    }
    for (key, value) in new.iter() {
        let keep = mode == MERGE && props.get_bytes(key).is_some();
        if !keep {
            props.set_bytes(key, value);
        }
    }
}

fn wants(mask: SubscriptionMask, facility: Facility) -> bool {
    mask.contains(match facility {
        Facility::Sink => SubscriptionMask::SINK,
        Facility::Source => SubscriptionMask::SOURCE,
        Facility::SinkInput => SubscriptionMask::SINK_INPUT,
        Facility::SourceOutput => SubscriptionMask::SOURCE_OUTPUT,
        Facility::Client => SubscriptionMask::CLIENT,
        _ => return false,
    })
}

fn is_device(index: Option<u32>, name: Option<&CStr>, known: &CStr, default: &CStr) -> bool {
    match (index, name) {
        (Some(index), _) if index != u32::MAX => index == 0,
        (_, Some(name)) => name == known || name == default,
        // Neither: the default one.
        _ => true,
    }
}

fn is_sink(index: Option<u32>, name: Option<&CStr>) -> bool {
    is_device(index, name, SINK_NAME, c"@DEFAULT_SINK@")
}

fn is_source(index: Option<u32>, name: Option<&CStr>) -> bool {
    is_device(index, name, SOURCE_NAME, c"@DEFAULT_SOURCE@")
}

impl Server {
    pub fn new(host: Host, distribution: &str) -> Arc<Server> {
        Arc::new(Server {
            host,
            distribution: distribution.to_owned(),
            state: Mutex::new(State {
                next: 1,
                clients: BTreeMap::new(),
                outputs: BTreeMap::new(),
                inputs: BTreeMap::new(),
                speakers: STEREO,
                sink: Level::full(2),
                source: Level::full(2),
                apps: None,
                naming: false,
            }),
        })
    }

    /// Follows the host's speakers for as long as the host says them.
    pub fn follow_speakers(self: &Arc<Self>) {
        let server = Arc::clone(self);
        spawn("speakers", move || {
            let followed = (server.host.sound)().and_then(|connection| {
                host::watch_speakers(connection, |mask| {
                    let mask = if positions(mask).is_empty() {
                        STEREO
                    } else {
                        mask
                    };
                    let mut state = lock(&server.state);
                    if state.speakers == mask {
                        return;
                    }
                    state.speakers = mask;
                    let loud = state.sink.volume.channels().first().copied();
                    let mut volume = ChannelVolume::empty();
                    for _ in 0..mask.count_ones() {
                        volume.push(loud.unwrap_or(Volume::NORM));
                    }
                    state.sink.volume = volume;
                    server.tell(&state, Facility::Sink, Event::Changed, SINK);
                    // Each stream opens again for the speakers there are now.
                    for output in state.outputs.values() {
                        output.changed.notify_all();
                    }
                })
            });
            if let Err(why) = followed {
                eprintln!("dsl-integration: the host's speakers are taken as stereo: {why}");
            }
        });
    }

    fn tell(&self, state: &State, facility: Facility, event: Event, index: u32) {
        for client in state.clients.values() {
            if wants(client.wants, facility) {
                client
                    .out
                    .command(&Command::SubscribeEvent(SubscriptionEvent {
                        event_facility: facility,
                        event_type: event,
                        index: Some(index),
                    }));
            }
        }
    }

    /// Serves one client until it goes.
    pub fn serve(self: &Arc<Self>, mut socket: UnixStream) {
        let (Ok(ours), Ok(writer)) = (socket.try_clone(), socket.try_clone()) else {
            return;
        };
        let (queue, waiting) = sync_channel(MAX_WAITING);
        spawn("client", move || write_all(writer, waiting));
        let out = Arc::new(Out {
            queue,
            process: process_of(&ours),
            socket: ours,
            version: Mutex::new(OLDEST),
        });
        let index = {
            let mut state = lock(&self.state);
            let index = state.next;
            state.next += 1;
            index
        };
        let mut message = Vec::new();
        while let Some((channel, seek)) = read_message(&mut socket, &mut message) {
            match channel {
                None => {
                    if !self.command(index, &out, &message) {
                        break;
                    }
                }
                Some(channel) => self.sound(index, &out, channel, seek, &message),
            }
        }
        let _ = socket.shutdown(Shutdown::Both);
        self.forget(index);
    }

    fn forget(&self, client: u32) {
        let mut state = lock(&self.state);
        let outputs: Vec<u32> = of_client(&state.outputs, client, |output| &output.about);
        let inputs: Vec<u32> = of_client(&state.inputs, client, |input| &input.about);
        for index in outputs {
            self.close_output(&mut state, index);
        }
        for index in inputs {
            self.close_input(&mut state, index);
        }
        if state.clients.remove(&client).is_some() {
            self.tell(&state, Facility::Client, Event::Removed, client);
        }
    }

    fn close_output(&self, state: &mut State, index: u32) -> bool {
        let Some(output) = state.outputs.remove(&index) else {
            return false;
        };
        lock(&output.state).gone = true;
        output.changed.notify_all();
        self.tell(state, Facility::SinkInput, Event::Removed, index);
        self.say_apps(state);
        true
    }

    fn close_input(&self, state: &mut State, index: u32) -> bool {
        let Some(input) = state.inputs.remove(&index) else {
            return false;
        };
        let mut inner = lock(&input.state);
        inner.gone = true;
        input.wake(&mut inner);
        self.tell(state, Facility::SourceOutput, Event::Removed, index);
        true
    }

    /// The name a stream has on the host's connection for it, and in the list of apps.
    fn line_name(&self, index: u32) -> String {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
        let distribution: String = self.distribution.chars().take(48).map(plain).collect();
        format!("{distribution} {index}")
    }

    /// Tells the host which app each stream is of and how loud the app has it.
    fn say_apps(&self, state: &mut State) {
        let Some(mut apps) = state.apps.take() else {
            return;
        };
        let streams = state
            .outputs
            .values()
            .map(|output| {
                let inner = lock(&output.state);
                let props = client_props(state, output.about.client, &inner.props);
                AppAudioStream {
                    stream: self.line_name(output.about.index),
                    package_name: app_id(&self.distribution, &props),
                    app_label: text(&props, Prop::ApplicationName).unwrap_or_default(),
                    volume: inner.level.loudest().min(1.0),
                    muted: inner.level.muted,
                }
            })
            .collect();
        if apps.send(&host::apps_frame(streams)).is_ok() {
            state.apps = Some(apps);
        }
    }

    /// Connects to what takes the apps' names, unless that is done.
    fn name_apps(self: &Arc<Self>) {
        if std::mem::replace(&mut lock(&self.state).naming, true) {
            return;
        }
        let server = Arc::clone(self);
        spawn("apps", move || {
            let named = (server.host.apps)().and_then(|mut connection| {
                host::name_apps(&mut *connection)?;
                let sender = connection
                    .try_clone_sender()
                    .ok_or("the connection is of one way")?;
                {
                    let mut state = lock(&server.state);
                    state.apps = Some(sender);
                    server.say_apps(&mut state);
                }
                loop {
                    let (app, volume, muted) = host::app_volume(&mut *connection)?;
                    server.host_set_volume(&app, volume, muted);
                }
            });
            if let Err::<(), String>(why) = named {
                eprintln!("dsl-integration: the host plays every app as one: {why}");
            }
            let mut state = lock(&server.state);
            state.apps = None;
            // The next stream tries again.
            state.naming = false;
        });
    }

    fn host_set_volume(&self, app: &str, volume: f32, muted: bool) {
        let mut state = lock(&self.state);
        let outputs: Vec<Arc<Output>> = state.outputs.values().cloned().collect();
        for output in outputs {
            {
                let mut inner = lock(&output.state);
                let props = client_props(&state, output.about.client, &inner.props);
                if app_id(&self.distribution, &props) != app {
                    continue;
                }
                let loud = Volume::from_linear(volume.clamp(0.0, 1.0));
                let mut all = ChannelVolume::empty();
                for _ in 0..inner.spec.channels {
                    all.push(loud);
                }
                inner.level = Level { volume: all, muted };
            }
            let index = output.about.index;
            self.tell(&state, Facility::SinkInput, Event::Changed, index);
        }
        self.say_apps(&mut state);
    }

    fn sound(&self, client: u32, out: &Out, channel: u32, seek: Seek, data: &[u8]) {
        let output = lock(&self.state).outputs.get(&channel).cloned();
        let Some(output) = output.filter(|output| output.about.client == client) else {
            return;
        };
        let fits = lock(&output.state).buffer.write(seek, data);
        output.changed.notify_all();
        if !fits {
            out.command(&Command::Overflow(channel));
        }
    }

    fn output(&self, client: u32, channel: u32) -> Result<Arc<Output>, PulseError> {
        lock(&self.state)
            .outputs
            .get(&channel)
            .filter(|output| output.about.client == client)
            .cloned()
            .ok_or(PulseError::NoEntity)
    }

    fn input(&self, client: u32, channel: u32) -> Result<Arc<Input>, PulseError> {
        lock(&self.state)
            .inputs
            .get(&channel)
            .filter(|input| input.about.client == client)
            .cloned()
            .ok_or(PulseError::NoEntity)
    }

    /// Does what a client asks. False when the client is to go.
    fn command(self: &Arc<Self>, client: u32, out: &Arc<Out>, message: &[u8]) -> bool {
        let known = lock(&self.state).clients.contains_key(&client);
        let mut rest = message;
        let (request, command) = match Command::read_tag_prefixed(&mut rest, out.version()) {
            Ok(read) => read,
            Err(pulse::ProtocolError::Unimplemented(request, _)) => {
                out.refuse(request, PulseError::NotImplemented);
                return true;
            }
            Err(_) => {
                // The number of the request comes after the command's, both with a tag.
                let request = message.get(6..10).map(|b| b.try_into().expect("4 bytes"));
                out.refuse(
                    request.map_or(u32::MAX, u32::from_be_bytes),
                    PulseError::Protocol,
                );
                return known;
            }
        };
        let answered = match command {
            Command::Auth(auth) => {
                if auth.version < OLDEST {
                    out.refuse(request, PulseError::Version);
                    return false;
                }
                let version = auth.version.min(NEWEST);
                out.reply(
                    request,
                    &pulse::AuthReply {
                        version: NEWEST,
                        use_memfd: false,
                        use_shm: false,
                    },
                );
                *lock(&out.version) = version;
                Ok(())
            }
            Command::SetClientName(props) => {
                let mut state = lock(&self.state);
                let new = !known;
                state
                    .clients
                    .entry(client)
                    .and_modify(|known| update(&mut known.props, REPLACE, props.clone()))
                    .or_insert_with(|| Client {
                        out: Arc::clone(out),
                        props,
                        wants: SubscriptionMask::empty(),
                    });
                out.reply(request, &pulse::SetClientNameReply { client_id: client });
                let event = if new { Event::New } else { Event::Changed };
                self.tell(&state, Facility::Client, event, client);
                Ok(())
            }
            _ if !known => {
                out.refuse(request, PulseError::AccessDenied);
                return false;
            }
            command => self.known_command(client, out, request, command),
        };
        if let Err(why) = answered {
            out.refuse(request, why);
        }
        true
    }

    fn known_command(
        self: &Arc<Self>,
        client: u32,
        out: &Arc<Out>,
        request: u32,
        command: Command,
    ) -> Result<(), PulseError> {
        match command {
            Command::CreatePlaybackStream(asked) => {
                return self.create_output(client, out, request, asked)
            }
            Command::CreateRecordStream(asked) => {
                return self.create_input(client, out, request, asked)
            }
            Command::DeletePlaybackStream(channel) => {
                self.output(client, channel)?;
                self.close_output(&mut lock(&self.state), channel);
            }
            Command::DeleteRecordStream(channel) => {
                self.input(client, channel)?;
                self.close_input(&mut lock(&self.state), channel);
            }
            Command::KillSinkInput(index) => {
                let mut state = lock(&self.state);
                let output = state.outputs.get(&index).cloned();
                let output = output.ok_or(PulseError::NoEntity)?;
                self.close_output(&mut state, index);
                (output.about.out).command(&Command::PlaybackStreamKilled(index));
            }
            Command::KillSourceOutput(index) => {
                let mut state = lock(&self.state);
                let input = state.inputs.get(&index).cloned();
                let input = input.ok_or(PulseError::NoEntity)?;
                self.close_input(&mut state, index);
                (input.about.out).command(&Command::RecordStreamKilled(index));
            }
            Command::KillClient(index) => {
                let state = lock(&self.state);
                let other = state.clients.get(&index).ok_or(PulseError::NoEntity)?;
                let _ = other.out.socket.shutdown(Shutdown::Both);
            }
            Command::CorkPlaybackStream(change) => {
                let output = self.output(client, change.channel)?;
                lock(&output.state).corked = change.cork;
                output.changed.notify_all();
                self.changed(Facility::SinkInput, change.channel);
            }
            Command::CorkRecordStream(change) => {
                let input = self.input(client, change.channel)?;
                let mut state = lock(&input.state);
                state.corked = change.cork;
                input.wake(&mut state);
                drop(state);
                self.changed(Facility::SourceOutput, change.channel);
            }
            Command::FlushPlaybackStream(channel) => {
                let output = self.output(client, channel)?;
                let mut state = lock(&output.state);
                let drained = state.buffer.flush();
                state.flush = true;
                let more = state.buffer.request();
                drop(state);
                output.changed.notify_all();
                if let Some(drained) = drained {
                    out.done(drained);
                }
                out.done(request);
                if let Some(length) = more {
                    out.command(&Command::Request(pulse::Request { channel, length }));
                }
                return Ok(());
            }
            Command::FlushRecordStream(channel) => {
                self.input(client, channel)?;
            }
            Command::TriggerPlaybackStream(channel) => {
                let output = self.output(client, channel)?;
                lock(&output.state).buffer.trigger();
                output.changed.notify_all();
            }
            Command::PrebufPlaybackStream(channel) => {
                let output = self.output(client, channel)?;
                lock(&output.state).buffer.wait_for_more();
            }
            Command::DrainPlaybackStream(channel) => {
                let output = self.output(client, channel)?;
                let nothing = lock(&output.state).buffer.drain(request);
                output.changed.notify_all();
                if !nothing {
                    return Ok(());
                }
            }
            Command::GetPlaybackLatency(asked) => {
                let output = self.output(client, asked.channel)?;
                let state = lock(&output.state);
                let (write_offset, read_offset) = state.buffer.at();
                let plays = !state.corked && state.buffer.plays();
                let since = state.since.elapsed().as_micros() as u64;
                out.reply(
                    request,
                    &pulse::PlaybackLatency {
                        sink_usec: state.delay.as_micros() as u64,
                        source_usec: 0,
                        playing: plays,
                        local_time: asked.now,
                        remote_time: SystemTime::now(),
                        write_offset,
                        read_offset,
                        underrun_for: if plays { 0 } else { since },
                        playing_for: if plays { since } else { 0 },
                    },
                );
                return Ok(());
            }
            Command::GetRecordLatency(asked) => {
                let input = self.input(client, asked.channel)?;
                let state = lock(&input.state);
                out.reply(
                    request,
                    &pulse::RecordLatency {
                        sink_usec: 0,
                        source_usec: 10_000,
                        playing: false,
                        local_time: asked.now,
                        remote_time: SystemTime::now(),
                        write_offset: state.sent as i64,
                        read_offset: state.sent as i64,
                    },
                );
                return Ok(());
            }
            Command::SetPlaybackStreamBufferAttr(asked) => {
                let output = self.output(client, asked.index)?;
                let mut state = lock(&output.state);
                let frame = frame_bytes(&state.spec).ok_or(PulseError::Internal)?;
                let second = frame * state.spec.sample_rate as usize;
                let attr = playback_attr(asked.buffer_attr, frame, second);
                state.buffer.set_attr(attr);
                let (more, delay) = (state.buffer.request(), state.delay);
                drop(state);
                output.changed.notify_all();
                out.reply(
                    request,
                    &pulse::SetPlaybackStreamBufferAttrReply {
                        buffer_attr: attr,
                        configured_sink_latency: delay.as_micros() as u64,
                    },
                );
                if let Some(length) = more {
                    let channel = asked.index;
                    out.command(&Command::Request(pulse::Request { channel, length }));
                }
                return Ok(());
            }
            Command::SetRecordStreamBufferAttr(asked) => {
                let input = self.input(client, asked.index)?;
                let mut state = lock(&input.state);
                state.fragment = fragment(asked.buffer_attr.fragment_size, &state.spec)
                    .ok_or(PulseError::Internal)?;
                let mut attr = asked.buffer_attr;
                attr.fragment_size = state.fragment as u32;
                out.reply(
                    request,
                    &pulse::SetRecordStreamBufferAttrReply {
                        buffer_attr: attr,
                        configured_source_latency: 10_000,
                    },
                );
                return Ok(());
            }
            Command::UpdatePlaybackStreamSampleRate(change) => {
                let output = self.output(client, change.index)?;
                let mut state = lock(&output.state);
                let spec = SampleSpec {
                    sample_rate: change.sample_rate,
                    ..state.spec
                };
                frame_bytes(&spec).ok_or(PulseError::Invalid)?;
                state.spec = spec;
            }
            Command::UpdateRecordStreamSampleRate(change) => {
                let input = self.input(client, change.index)?;
                let mut state = lock(&input.state);
                let spec = SampleSpec {
                    sample_rate: change.sample_rate,
                    ..state.spec
                };
                frame_bytes(&spec).ok_or(PulseError::Invalid)?;
                state.spec = spec;
            }
            Command::SetPlaybackStreamName(change) => {
                lock(&self.output(client, change.index)?.state).name = change.name;
                self.changed(Facility::SinkInput, change.index);
            }
            Command::SetRecordStreamName(change) => {
                lock(&self.input(client, change.index)?.state).name = change.name;
                self.changed(Facility::SourceOutput, change.index);
            }
            Command::UpdatePlaybackStreamProplist(change) => {
                let output = self.output(client, change.index)?;
                update(
                    &mut lock(&output.state).props,
                    change.mode as u32,
                    change.props,
                );
                self.changed(Facility::SinkInput, change.index);
            }
            Command::UpdateRecordStreamProplist(change) => {
                let input = self.input(client, change.index)?;
                update(
                    &mut lock(&input.state).props,
                    change.mode as u32,
                    change.props,
                );
                self.changed(Facility::SourceOutput, change.index);
            }
            Command::UpdateClientProplist(change) => {
                let mut state = lock(&self.state);
                if let Some(known) = state.clients.get_mut(&client) {
                    update(&mut known.props, change.mode as u32, change.props);
                }
                self.say_apps(&mut state);
                self.tell(&state, Facility::Client, Event::Changed, client);
            }
            Command::SetSinkInputVolume(change) => {
                self.set_output(change.index, |level, _| level.volume = change.volume)?;
            }
            Command::SetSinkInputMute(change) => {
                self.set_output(change.index, |level, _| level.muted = change.mute)?;
            }
            Command::SetSourceOutputVolume(change) => {
                self.set_input(change.index, |level| level.volume = change.volume)?;
            }
            Command::SetSourceOutputMute(change) => {
                self.set_input(change.index, |level| level.muted = change.mute)?;
            }
            Command::SetSinkVolume(change) => {
                self.set_sink(change.device_index, change.device_name, |level| {
                    level.volume = change.volume
                })?;
            }
            Command::SetSinkMute(change) => {
                self.set_sink(change.device_index, change.device_name, |level| {
                    level.muted = change.mute
                })?;
            }
            Command::SetSourceVolume(change) => {
                self.set_source(change.device_index, change.device_name, |level| {
                    level.volume = change.volume
                })?;
            }
            Command::SetSourceMute(change) => {
                self.set_source(change.device_index, change.device_name, |level| {
                    level.muted = change.mute
                })?;
            }
            Command::Subscribe(mask) => {
                if let Some(known) = lock(&self.state).clients.get_mut(&client) {
                    known.wants = mask;
                }
            }
            Command::LookupSink(name) => {
                if !is_sink(None, Some(&name)) {
                    return Err(PulseError::NoEntity);
                }
                out.reply(request, &pulse::LookupReply(SINK));
                return Ok(());
            }
            Command::LookupSource(name) => {
                if !is_source(None, Some(&name)) {
                    return Err(PulseError::NoEntity);
                }
                out.reply(request, &pulse::LookupReply(SOURCE));
                return Ok(());
            }
            Command::Stat => {
                out.reply(request, &pulse::StatInfo::default());
                return Ok(());
            }
            Command::GetServerInfo => {
                let state = lock(&self.state);
                out.reply(request, &server_info(&state));
                return Ok(());
            }
            Command::GetSinkInfo(asked) => {
                if !is_sink(asked.index, asked.name.as_deref()) {
                    return Err(PulseError::NoEntity);
                }
                out.reply(request, &sink_info(&lock(&self.state)));
                return Ok(());
            }
            Command::GetSinkInfoList => {
                out.reply(request, &vec![sink_info(&lock(&self.state))]);
                return Ok(());
            }
            Command::GetSourceInfo(asked) => {
                if !is_source(asked.index, asked.name.as_deref()) {
                    return Err(PulseError::NoEntity);
                }
                out.reply(request, &source_info(&lock(&self.state)));
                return Ok(());
            }
            Command::GetSourceInfoList => {
                out.reply(request, &vec![source_info(&lock(&self.state))]);
                return Ok(());
            }
            Command::GetClientInfo(index) => {
                let state = lock(&self.state);
                let known = state.clients.get(&index).ok_or(PulseError::NoEntity)?;
                out.reply(request, &client_info(index, known));
                return Ok(());
            }
            Command::GetClientInfoList => {
                let state = lock(&self.state);
                let all: Vec<_> = (state.clients.iter())
                    .map(|(index, known)| client_info(*index, known))
                    .collect();
                out.reply(request, &all);
                return Ok(());
            }
            Command::GetSinkInputInfo(index) => {
                let state = lock(&self.state);
                let output = state.outputs.get(&index).ok_or(PulseError::NoEntity)?;
                out.reply(request, &output_info(&state, output));
                return Ok(());
            }
            Command::GetSinkInputInfoList => {
                let state = lock(&self.state);
                let all: Vec<_> = (state.outputs.values())
                    .map(|output| output_info(&state, output))
                    .collect();
                out.reply(request, &all);
                return Ok(());
            }
            Command::GetSourceOutputInfo(index) => {
                let state = lock(&self.state);
                let input = state.inputs.get(&index).ok_or(PulseError::NoEntity)?;
                out.reply(request, &input_info(&state, input));
                return Ok(());
            }
            Command::GetSourceOutputInfoList => {
                let state = lock(&self.state);
                let all: Vec<_> = (state.inputs.values())
                    .map(|input| input_info(&state, input))
                    .collect();
                out.reply(request, &all);
                return Ok(());
            }
            // There is one of each device, which is the default and is the host's to suspend,
            // and there are no modules, cards or kept samples.
            Command::SetDefaultSink(name) if is_sink(None, Some(&name)) => {}
            Command::SetDefaultSource(name) if is_source(None, Some(&name)) => {}
            Command::MoveSinkInput(_)
            | Command::MoveSourceOutput(_)
            | Command::SuspendSink(_)
            | Command::SuspendSource(_)
            | Command::GetCardInfoList
            | Command::GetModuleInfoList
            | Command::GetSampleInfoList => {}
            // An app that plays a kept sample plays the sound itself when there is none.
            Command::PlaySample(_)
            | Command::RemoveSample(_)
            | Command::GetSampleInfo(_)
            | Command::GetModuleInfo(_)
            | Command::GetCardInfo(_)
            | Command::UnloadModule(_)
            | Command::SetDefaultSink(_)
            | Command::SetDefaultSource(_) => return Err(PulseError::NoEntity),
            Command::Extension(_) => return Err(PulseError::NoExtension),
            Command::Exit | Command::LoadModule(_) => return Err(PulseError::AccessDenied),
            _ => return Err(PulseError::NotSupported),
        }
        out.done(request);
        Ok(())
    }

    fn changed(&self, facility: Facility, index: u32) {
        let mut state = lock(&self.state);
        self.say_apps(&mut state);
        self.tell(&state, facility, Event::Changed, index);
    }

    fn set_output(
        &self,
        index: u32,
        change: impl FnOnce(&mut Level, &SampleSpec),
    ) -> Result<(), PulseError> {
        let output = lock(&self.state).outputs.get(&index).cloned();
        let output = output.ok_or(PulseError::NoEntity)?;
        {
            let mut state = lock(&output.state);
            let spec = state.spec;
            change(&mut state.level, &spec);
        }
        self.changed(Facility::SinkInput, index);
        Ok(())
    }

    fn set_input(&self, index: u32, change: impl FnOnce(&mut Level)) -> Result<(), PulseError> {
        let input = lock(&self.state).inputs.get(&index).cloned();
        let input = input.ok_or(PulseError::NoEntity)?;
        change(&mut lock(&input.state).level);
        self.changed(Facility::SourceOutput, index);
        Ok(())
    }

    fn set_sink(
        &self,
        index: Option<u32>,
        name: Option<CString>,
        change: impl FnOnce(&mut Level),
    ) -> Result<(), PulseError> {
        if !is_sink(index, name.as_deref()) {
            return Err(PulseError::NoEntity);
        }
        change(&mut lock(&self.state).sink);
        self.changed(Facility::Sink, SINK);
        Ok(())
    }

    fn set_source(
        &self,
        index: Option<u32>,
        name: Option<CString>,
        change: impl FnOnce(&mut Level),
    ) -> Result<(), PulseError> {
        if !is_source(index, name.as_deref()) {
            return Err(PulseError::NoEntity);
        }
        change(&mut lock(&self.state).source);
        self.changed(Facility::Source, SOURCE);
        Ok(())
    }

    fn create_output(
        self: &Arc<Self>,
        client: u32,
        out: &Arc<Out>,
        request: u32,
        asked: pulse::PlaybackStreamParams,
    ) -> Result<(), PulseError> {
        if !is_sink(asked.sink_index, asked.sink_name.as_deref()) {
            return Err(PulseError::NoEntity);
        }
        let (spec, map) = format_of(asked.sample_spec, asked.channel_map, &asked.formats)?;
        let frame = frame_bytes(&spec).ok_or(PulseError::Invalid)?;
        let attr = playback_attr(asked.buffer_attr, frame, frame * spec.sample_rate as usize);
        let level = Level {
            volume: volume_for(asked.cvolume, spec.channels),
            muted: asked.flags.start_muted.unwrap_or(false),
        };
        let name = stream_name(&asked.props);
        let output = {
            let mut state = lock(&self.state);
            if of_client(&state.outputs, client, |o| &o.about).len() >= MAX_STREAMS {
                return Err(PulseError::TooLarge);
            }
            let index = state.next;
            state.next += 1;
            let output = Arc::new(Output {
                about: About {
                    index,
                    client,
                    out: Arc::clone(out),
                    map,
                },
                state: Mutex::new(OutputState {
                    spec,
                    buffer: Buffer::new(attr, frame, silence(spec.format)),
                    corked: asked.flags.start_corked,
                    gone: false,
                    flush: false,
                    name,
                    props: asked.props,
                    level,
                    delay: Duration::from_millis(40),
                    since: Instant::now(),
                }),
                changed: Condvar::new(),
            });
            state.outputs.insert(index, Arc::clone(&output));
            out.reply(
                request,
                &pulse::CreatePlaybackStreamReply {
                    channel: index,
                    stream_index: index,
                    requested_bytes: attr.target_length,
                    buffer_attr: attr,
                    sample_spec: spec,
                    channel_map: map,
                    stream_latency: 40_000,
                    sink_index: SINK,
                    sink_name: Some(SINK_NAME.to_owned()),
                    suspended: false,
                    format: stream_format::describe(&spec),
                },
            );
            self.say_apps(&mut state);
            self.tell(&state, Facility::SinkInput, Event::New, index);
            output
        };
        self.name_apps();
        let server = Arc::clone(self);
        spawn("playback", move || server.play(&output));
        Ok(())
    }

    fn create_input(
        self: &Arc<Self>,
        client: u32,
        out: &Arc<Out>,
        request: u32,
        asked: pulse::RecordStreamParams,
    ) -> Result<(), PulseError> {
        if !is_source(asked.source_index, asked.source_name.as_deref())
            || asked.direct_on_input_index.is_some_and(|i| i != u32::MAX)
        {
            return Err(PulseError::NoEntity);
        }
        let (spec, map) = format_of(asked.sample_spec, asked.channel_map, &asked.formats)?;
        let fragment =
            fragment(asked.buffer_attr.fragment_size, &spec).ok_or(PulseError::Invalid)?;
        let mut attr = asked.buffer_attr;
        attr.fragment_size = fragment as u32;
        attr.max_length = attr.max_length.min(4 * 1024 * 1024).max(attr.fragment_size);
        let level = Level {
            volume: volume_for(asked.cvolume, spec.channels),
            muted: asked.flags.start_muted.unwrap_or(false),
        };
        let name = stream_name(&asked.props);
        let input = {
            let mut state = lock(&self.state);
            if of_client(&state.inputs, client, |i| &i.about).len() >= MAX_STREAMS {
                return Err(PulseError::TooLarge);
            }
            let index = state.next;
            state.next += 1;
            let input = Arc::new(Input {
                about: About {
                    index,
                    client,
                    out: Arc::clone(out),
                    map,
                },
                state: Mutex::new(InputState {
                    spec,
                    corked: asked.flags.start_corked,
                    gone: false,
                    name,
                    props: asked.props,
                    level,
                    fragment,
                    closer: None,
                    sent: 0,
                }),
                changed: Condvar::new(),
            });
            state.inputs.insert(index, Arc::clone(&input));
            out.reply(
                request,
                &pulse::CreateRecordStreamReply {
                    channel: index,
                    stream_index: index,
                    buffer_attr: attr,
                    sample_spec: spec,
                    channel_map: map,
                    stream_latency: 10_000,
                    sink_index: SOURCE,
                    sink_name: Some(SOURCE_NAME.to_owned()),
                    suspended: false,
                    format: stream_format::describe(&spec),
                },
            );
            self.tell(&state, Facility::SourceOutput, Event::New, index);
            input
        };
        let server = Arc::clone(self);
        spawn("recording", move || server.record(&input));
        Ok(())
    }

    /// Plays a stream until it is gone.
    fn play(&self, output: &Output) {
        let out = &output.about.out;
        let channel = output.about.index;
        let mut line: Option<Line> = None;
        // Said of nobody when the kernel does not listen.
        let mut told: Option<Option<States>> = None;
        let mut resumed = true;
        let mut state = lock(&output.state);
        while !state.gone {
            let now = Instant::now();
            if let Some(open) = &mut line {
                if let Some((_, request)) = open.heard.take_if(|(when, _)| *when <= now) {
                    out.done(request);
                }
                if std::mem::take(&mut state.flush) {
                    open.flush();
                }
            }
            let plays = !state.corked && state.buffer.plays();
            // What the thread sleeps to, or nothing when only a change wakes it.
            let until = match &line {
                None if plays => None,
                None => {
                    state.flush = false;
                    told = None;
                    state = wait(&output.changed, state, None);
                    continue;
                }
                Some(open) if plays => Some(open.next),
                // The host plays what it has, and then the device rests.
                Some(open) => Some(open.next + open.delay()),
            };
            if let Some(until) = until.filter(|until| *until > now) {
                let heard = line.as_ref().and_then(|line| line.heard);
                let until = heard.map_or(until, |(when, _)| when.min(until));
                state = wait(&output.changed, state, Some(until - now));
                continue;
            }
            if !plays {
                if let Some((_, request)) = line.take().and_then(|line| line.heard) {
                    out.done(request);
                }
                resumed = true;
                continue;
            }
            let speakers = lock_after(state, &self.state, |all| all.speakers);
            // Opening waits for the host, so nothing is held meanwhile.
            state = lock(&output.state);
            let spec = state.spec;
            if line
                .as_ref()
                .is_none_or(|line| line.speakers != speakers || line.spec != spec)
            {
                drop(state);
                told.get_or_insert_with(|| tell_heard(out.process));
                let heard = line.take().and_then(|line| line.heard);
                line = Some(Line::open(
                    self.host.sound,
                    &self.line_name(channel),
                    speakers,
                    spec,
                    &output.about.map,
                    heard,
                ));
                state = lock(&output.state);
                state.delay = line.as_ref().map_or(Duration::ZERO, Line::delay);
                continue;
            }
            let Some(open) = &mut line else { continue };
            let frame = frame_bytes(&spec).unwrap_or(1);
            let (mut sound, mut told) = (Vec::new(), Told::default());
            let wanted = open.resampler.input_for(PIECE) * frame;
            state.buffer.take(wanted, &mut sound, &mut told, resumed);
            let more = state.buffer.request();
            let level = state.level;
            if resumed || told.underflow.is_some() {
                state.since = now;
            }
            resumed = told.underflow.is_some();
            drop(state);

            if told.started {
                out.command(&Command::Started(channel));
            }
            if let Some(length) = more {
                out.command(&Command::Request(pulse::Request { channel, length }));
            }
            if let Some(offset) = told.underflow {
                out.command(&Command::Underflow(pulse::Underflow { channel, offset }));
            }
            let (sink, host_has_apps) = {
                let all = lock(&self.state);
                (all.sink, all.apps.is_some())
            };
            open.play(&sound, &level, &sink, host_has_apps);
            open.next = if now > open.next + Duration::from_millis(100) {
                now
            } else {
                open.next
            } + Duration::from_millis(10);
            if let Some(request) = told.drained {
                open.heard = Some((open.next + open.delay(), request));
            }
            state = lock(&output.state);
        }
    }

    /// Records for a stream until it is gone.
    fn record(&self, input: &Input) {
        let out = &input.about.out;
        let channel = input.about.index;
        loop {
            {
                let mut state = lock(&input.state);
                while state.corked && !state.gone {
                    state = wait(&input.changed, state, None);
                }
                if state.gone {
                    return;
                }
            }
            let opened = (self.host.sound)().and_then(|mut connection| {
                host::record(&mut *connection, &self.line_name(channel))?;
                let closer = connection.closer().map_err(|why| why.to_string())?;
                Ok((connection, closer))
            });
            let (mut connection, closer) = match opened {
                Ok(opened) => opened,
                Err(why) => {
                    eprintln!("dsl-integration: the microphone does not record: {why}");
                    let mut state = lock(&self.state);
                    if self.close_input(&mut state, channel) {
                        out.command(&Command::RecordStreamKilled(channel));
                    }
                    return;
                }
            };
            {
                let mut state = lock(&input.state);
                state.closer = Some(closer);
                // It may have been corked while the microphone opened.
                input.wake(&mut state);
            }
            let from = positions(STEREO);
            let to: Vec<_> = (&input.about.map).into_iter().collect();
            let mix = Mix::new(&from, &to);
            let mut rate = 0;
            let mut resampler = Resampler::new(to.len(), HOST_RATE, HOST_RATE);
            let mut waiting = Vec::new();
            while let Ok(sound) = host::recorded(&mut *connection) {
                let source = lock(&self.state).source;
                let mut state = lock(&input.state);
                if state.corked || state.gone {
                    break;
                }
                if state.spec.sample_rate != rate {
                    rate = state.spec.sample_rate;
                    resampler = Resampler::new(to.len(), HOST_RATE, rate);
                }
                let (mut samples, mut mixed, mut resampled) = (Vec::new(), Vec::new(), Vec::new());
                decode(pulse::SampleFormat::S16Le, &sound, &mut samples);
                mix.run(&samples, &[source.of(0), source.of(1)], &mut mixed);
                for (at, sample) in mixed.iter_mut().enumerate() {
                    *sample *= state.level.of(at % to.len());
                }
                resampler.run(&mixed, &mut resampled);
                encode(state.spec.format, &resampled, &mut waiting);
                while waiting.len() >= state.fragment {
                    let piece: Vec<u8> = waiting.drain(..state.fragment).collect();
                    let mut message = Vec::with_capacity(piece.len() + 20);
                    if pulse::write_memblock(&mut message, channel, &piece, 0).is_ok() {
                        out.send(message);
                        state.sent += piece.len() as u64;
                    }
                }
            }
            lock(&input.state).closer = None;
            connection.close();
            // The host closed it: the device went, or its service did. The next opening says.
            let state = lock(&input.state);
            if !state.corked && !state.gone {
                drop(state);
                let mut all = lock(&self.state);
                if self.close_input(&mut all, channel) {
                    out.command(&Command::RecordStreamKilled(channel));
                }
                return;
            }
        }
    }
}

/// An open way to the host's speakers for one stream.
struct Line {
    /// `None` when the host does not play it: the app goes on, unheard.
    playing: Option<Playing>,
    speakers: u32,
    spec: SampleSpec,
    mix: Mix,
    resampler: Resampler,
    /// When the next piece is due.
    next: Instant,
    /// When all of the sound was heard that a client waits for, and its request.
    heard: Option<(Instant, u32)>,
}

impl Line {
    fn open(
        connect: Connect,
        name: &str,
        speakers: u32,
        spec: SampleSpec,
        map: &ChannelMap,
        heard: Option<(Instant, u32)>,
    ) -> Line {
        let playing = connect().and_then(|connection| Playing::open(connection, name, speakers));
        let playing = match playing {
            Ok(playing) => Some(playing),
            Err(why) => {
                eprintln!("dsl-integration: the host does not play a stream: {why}");
                None
            }
        };
        let from: Vec<_> = map.into_iter().collect();
        let to = positions(speakers);
        Line {
            playing,
            speakers,
            spec,
            mix: Mix::new(&from, &to),
            resampler: Resampler::new(to.len(), spec.sample_rate, HOST_RATE),
            next: Instant::now(),
            heard,
        }
    }

    fn delay(&self) -> Duration {
        self.playing
            .as_ref()
            .map_or(Duration::ZERO, |playing| playing.delay)
    }

    fn flush(&mut self) {
        if let Some(playing) = &mut self.playing {
            let _ = playing.flush();
        }
    }

    /// Sends `sound` at the stream's level and the device's. A host that has the apps in its own
    /// mixer sets the stream's volume there, as loud as the sound itself at most; what a client
    /// asks beyond that, and between its channels, is done here.
    fn play(&mut self, sound: &[u8], level: &Level, sink: &Level, host_has_apps: bool) {
        let Some(playing) = &mut self.playing else {
            return;
        };
        let channels = usize::from(self.spec.channels);
        let host_has = if host_has_apps {
            level.loudest().min(1.0)
        } else {
            1.0
        };
        let gains: Vec<f32> = (0..channels)
            .map(|channel| {
                let heard = Level {
                    muted: level.muted && !host_has_apps,
                    ..*level
                };
                if host_has > 0.0 {
                    heard.of(channel) / host_has
                } else {
                    0.0
                }
            })
            .collect();
        let (mut samples, mut mixed, mut resampled) = (Vec::new(), Vec::new(), Vec::new());
        decode(self.spec.format, sound, &mut samples);
        self.mix.run(&samples, &gains, &mut mixed);
        let speakers = self.speakers.count_ones() as usize;
        for (at, sample) in mixed.iter_mut().enumerate() {
            *sample *= sink.of(at % speakers);
        }
        self.resampler.run(&mixed, &mut resampled);
        if resampled.is_empty() {
            return;
        }
        let mut bytes = Vec::with_capacity(resampled.len() * 2);
        encode(pulse::SampleFormat::S16Le, &resampled, &mut bytes);
        if let Err(why) = playing.play(bytes, resampled.len() / speakers) {
            eprintln!("dsl-integration: the host stopped playing a stream: {why}");
            self.playing = None;
        }
    }
}

/// Reads `other` once `held` is let go: the server's state is always locked first.
fn lock_after<A, B, T>(held: MutexGuard<'_, A>, other: &Mutex<B>, read: impl Fn(&B) -> T) -> T {
    drop(held);
    read(&lock(other))
}

fn wait<'a, T>(
    changed: &Condvar,
    state: MutexGuard<'a, T>,
    most: Option<Duration>,
) -> MutexGuard<'a, T> {
    match most {
        None => changed.wait(state).unwrap_or_else(|held| held.into_inner()),
        Some(most) => match changed.wait_timeout(state, most) {
            Ok((state, _)) => state,
            Err(held) => held.into_inner().0,
        },
    }
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) {
    if let Err(why) = std::thread::Builder::new().name(name.into()).spawn(run) {
        eprintln!("dsl-integration: no thread for {name}: {why}");
    }
}

fn write_all(mut socket: UnixStream, waiting: Receiver<Vec<u8>>) {
    while let Ok(message) = waiting.recv() {
        if socket.write_all(&message).is_err() {
            break;
        }
    }
    let _ = socket.shutdown(Shutdown::Both);
}

/// Reads one message: a command, or sound for a channel with where in the stream it goes.
fn read_message(socket: &mut UnixStream, message: &mut Vec<u8>) -> Option<(Option<u32>, Seek)> {
    let mut head = [0u8; 20];
    socket.read_exact(&mut head).ok()?;
    let word = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().expect("4 bytes"));
    let (length, channel) = (word(0) as usize, word(4));
    let offset = (u64::from(word(8)) << 32 | u64::from(word(12))) as i64;
    let flags = word(16);
    // The upper bits say that the sound is in memory both sides have, which is never agreed on.
    if length > MAX_MESSAGE || flags & 0xff00_0000 != 0 {
        return None;
    }
    message.resize(length, 0);
    socket.read_exact(message).ok()?;
    let seek = match flags & 0xff {
        0 => Seek::Written(offset),
        1 => Seek::Start(offset),
        2 => Seek::Read(offset),
        // From the end, which is where the last write ended.
        3 => Seek::Written(offset),
        _ => return None,
    };
    Some(((channel != u32::MAX).then_some(channel), seek))
}

fn of_client<T>(streams: &BTreeMap<u32, Arc<T>>, client: u32, about: fn(&T) -> &About) -> Vec<u32> {
    streams
        .iter()
        .filter(|(_, stream)| about(stream).client == client)
        .map(|(index, _)| *index)
        .collect()
}

fn stream_name(props: &Props) -> CString {
    let name = text(props, Prop::MediaName).unwrap_or_else(|| "Playback".into());
    CString::new(name).unwrap_or_default()
}

fn format_of(
    spec: SampleSpec,
    map: ChannelMap,
    formats: &[pulse::FormatInfo],
) -> Result<(SampleSpec, ChannelMap), PulseError> {
    if formats.is_empty() || frame_bytes(&spec).is_some() {
        let map = if map.num_channels() == spec.channels {
            map
        } else {
            stream_format::usual_map(spec.channels.min(32))
        };
        return Ok((spec, map));
    }
    stream_format::from_formats(formats).ok_or(PulseError::NotSupported)
}

fn volume_for(asked: Option<ChannelVolume>, channels: u8) -> ChannelVolume {
    asked
        .filter(|volume| volume.channels().len() == usize::from(channels))
        .unwrap_or_else(|| ChannelVolume::norm(channels))
}

/// The bytes a recording is sent in: what the client asked, in whole frames, or 20 ms.
fn fragment(asked: u32, spec: &SampleSpec) -> Option<usize> {
    let frame = frame_bytes(spec)?;
    let second = frame * spec.sample_rate as usize;
    let bytes = match asked {
        0 | u32::MAX => second / 50,
        asked => (asked as usize).min(second),
    };
    Some((bytes / frame).max(1) * frame)
}

fn client_props(state: &State, client: u32, stream: &Props) -> Props {
    match state.clients.get(&client) {
        Some(client) => joined(&client.props, stream),
        None => stream.clone(),
    }
}

fn host_spec(speakers: u32) -> SampleSpec {
    SampleSpec {
        format: pulse::SampleFormat::S16Le,
        channels: speakers.count_ones() as u8,
        sample_rate: HOST_RATE,
    }
}

fn server_info(state: &State) -> pulse::ServerInfo {
    pulse::ServerInfo {
        server_name: Some(c"pulseaudio".to_owned()),
        // The version of PulseAudio that speaks the newest protocol spoken here.
        server_version: Some(c"17.0".to_owned()),
        user_name: None,
        host_name: None,
        sample_spec: host_spec(state.speakers),
        cookie: 0,
        default_sink_name: Some(SINK_NAME.to_owned()),
        default_source_name: Some(SOURCE_NAME.to_owned()),
        channel_map: channel_map(state.speakers),
    }
}

fn device_props(class: &CStr) -> Props {
    let mut props = Props::new();
    props.set(Prop::DeviceClass, class);
    props
}

fn sink_info(state: &State) -> pulse::SinkInfo {
    let spec = host_spec(state.speakers);
    pulse::SinkInfo {
        index: SINK,
        name: SINK_NAME.to_owned(),
        description: Some(c"Host speakers".to_owned()),
        props: device_props(c"sound"),
        state: if state.outputs.is_empty() {
            pulse::SinkState::Suspended
        } else {
            pulse::SinkState::Running
        },
        sample_spec: spec,
        channel_map: channel_map(state.speakers),
        cvolume: state.sink.volume,
        muted: state.sink.muted,
        flags: pulse::SinkFlags::LATENCY | pulse::SinkFlags::DECIBEL_VOLUME,
        actual_latency: 40_000,
        configured_latency: 40_000,
        driver: Some(DRIVER.to_owned()),
        base_volume: Volume::NORM,
        volume_steps: Some(Volume::NORM.as_u32() + 1),
        formats: vec![pulse::FormatInfo::new(pulse::FormatEncoding::Pcm)],
        ..Default::default()
    }
}

fn source_info(state: &State) -> pulse::SourceInfo {
    pulse::SourceInfo {
        index: SOURCE,
        name: SOURCE_NAME.to_owned(),
        description: Some(c"Host microphone".to_owned()),
        props: device_props(c"sound"),
        state: if state.inputs.is_empty() {
            pulse::SourceState::Suspended
        } else {
            pulse::SourceState::Running
        },
        sample_spec: host_spec(STEREO),
        channel_map: channel_map(STEREO),
        cvolume: state.source.volume,
        muted: state.source.muted,
        flags: pulse::SourceFlags::LATENCY | pulse::SourceFlags::DECIBEL_VOLUME,
        actual_latency: 10_000,
        configured_latency: 10_000,
        driver: Some(DRIVER.to_owned()),
        base_volume: Volume::NORM,
        volume_steps: Some(Volume::NORM.as_u32() + 1),
        formats: vec![pulse::FormatInfo::new(pulse::FormatEncoding::Pcm)],
        ..Default::default()
    }
}

fn client_info(index: u32, client: &Client) -> pulse::ClientInfo {
    let name = text(&client.props, Prop::ApplicationName).unwrap_or_default();
    pulse::ClientInfo {
        index,
        name: CString::new(name).unwrap_or_default(),
        driver: Some(DRIVER.to_owned()),
        props: client.props.clone(),
        ..Default::default()
    }
}

fn output_info(state: &State, output: &Output) -> pulse::SinkInputInfo {
    let inner = lock(&output.state);
    pulse::SinkInputInfo {
        index: output.about.index,
        name: inner.name.clone(),
        client_index: Some(output.about.client),
        sink_index: SINK,
        sample_spec: inner.spec,
        channel_map: output.about.map,
        cvolume: inner.level.volume,
        buffer_latency: inner
            .spec
            .bytes_to_duration(inner.buffer.waiting())
            .as_micros() as u64,
        sink_latency: inner.delay.as_micros() as u64,
        driver: Some(DRIVER.to_owned()),
        props: client_props(state, output.about.client, &inner.props),
        muted: inner.level.muted,
        corked: inner.corked,
        has_volume: true,
        volume_writable: true,
        format: stream_format::describe(&inner.spec),
        ..Default::default()
    }
}

fn input_info(state: &State, input: &Input) -> pulse::SourceOutputInfo {
    let inner = lock(&input.state);
    pulse::SourceOutputInfo {
        index: input.about.index,
        name: inner.name.clone(),
        client_index: Some(input.about.client),
        source_index: SOURCE,
        sample_spec: inner.spec,
        channel_map: input.about.map,
        cvolume: inner.level.volume,
        source_latency: 10_000,
        driver: Some(DRIVER.to_owned()),
        props: client_props(state, input.about.client, &inner.props),
        muted: inner.level.muted,
        corked: inner.corked,
        has_volume: true,
        volume_writable: true,
        format: stream_format::describe(&inner.spec),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x_fr17_the_sound_of_a_mixer_may_be_anybodys() {
        assert_eq!(whose(7, Some("firefox\n")), 7);
        assert_eq!(whose(7, Some("pipewire\n")), 0);
        // The process is gone, or the kernel did not say which it is.
        assert_eq!(whose(7, None), 0);
        assert_eq!(whose(0, None), 0);
    }

    #[test]
    fn x_fr17_the_process_behind_a_connection_is_known() {
        let (ours, _theirs) = UnixStream::pair().unwrap();
        assert_eq!(process_of(&ours), std::process::id());
    }
}
