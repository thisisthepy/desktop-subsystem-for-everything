//! The guest's sound, played on the host: the audio port's streams, the jitter buffer that
//! absorbs late deliveries, and the conversion to the output device's format.
//!
//! The guest's audio HAL opens one connection to the audio port for each output stream. It
//! sends sound at 48 kHz in 16-bit samples, one for each speaker of the layout the host gave it
//! (stereo up to 7.1), paced by its own clock, and never waits for the host. The host keeps a
//! short queue of it ([`JitterBuffer`]), so a delivery that comes a little late still plays on
//! time, and the platform's player pulls from that queue at the device's pace through a
//! [`Renderer`], which converts to the device's format. When the queue runs dry the device plays
//! silence; nothing ever waits on the guest.
//!
//! The same port carries the microphone. A connection that opens with AudioInputOpen is an
//! input stream: the host opens the default capture device for as long as the connection is
//! open, and sends what it records to the guest as it comes ([`serve_stream`]). When the host
//! lets no program record, the guest is told why and the stream does not open.
//!
//! A connection that opens with AudioLayoutWatch tells the audio module the speakers its
//! outputs play: the default output device's, up to 7.1 ([`SpeakerLayout::for_guest`]), now
//! and each time the platform reports that the device or its format changed.
//!
//! The guest sends every output at full scale, whatever the guest's media volume is; the host's
//! volume is the only one applied (each host plays an app's output at that app's volume).
//! Nothing here changes a sample's level, and [`BufferStats::peak`] records how loud the
//! guest's sound arrived.
//!
//! Nothing here names a host operating system API. The platform supplies the devices through
//! [`AudioDevice`].

// Each host's `AudioDevice`: its default output and capture devices.
#[cfg(windows)]
#[path = "audio.mingw.rs"]
pub mod host;
#[cfg(target_os = "linux")]
#[path = "audio.linux.rs"]
pub mod host;
#[cfg(target_os = "macos")]
#[path = "audio.macos.rs"]
pub mod host;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use dsx_protocol::control::envelope::Body;
use dsx_protocol::control::{
    AudioInputOpen, AudioInputOpened, AudioOutputCommand, AudioOutputLayout, AudioOutputOpen,
    AudioOutputReady, AudioPcm, AudioSampleFormat, Envelope, Role,
};
use dsx_protocol::handshake::{host_accept_open, local_hello};
use dsx_protocol::{decode, decode_bytes, encode, encode_parts, with_borrowed};
use dsx_transport::{Bytes, Connection, FrameSender, Listener, Stop, TransportError};

/// The number the guest's audio HAL is known by,
/// where one is told that the host serves it.
pub const AUDIO_PORT: u32 = 5568;

/// The one rate the guest sends, in frames per second.
pub const SAMPLE_RATE: u32 = 48_000;

/// The channels of the guest's microphone, and of an output whose layout is stereo (left,
/// right).
pub const CHANNELS: u16 = 2;

/// Bytes in one frame of the guest's stereo format (two 16-bit samples).
pub const BYTES_PER_FRAME: usize = 4;

/// The most channels a guest output carries: 7.1.
pub const MAX_CHANNELS: usize = 8;

/// The speakers of an output, one bit per speaker, in the order of `WAVEFORMATEXTENSIBLE`'s
/// `dwChannelMask` and of Android's `AudioChannelLayout`. A frame carries one sample for each
/// speaker, in the order of their bits, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpeakerLayout(u32);

impl SpeakerLayout {
    pub const FRONT_LEFT: u32 = 0x1;
    pub const FRONT_RIGHT: u32 = 0x2;
    pub const FRONT_CENTER: u32 = 0x4;
    pub const LOW_FREQUENCY: u32 = 0x8;
    pub const BACK_LEFT: u32 = 0x10;
    pub const BACK_RIGHT: u32 = 0x20;
    pub const FRONT_LEFT_OF_CENTER: u32 = 0x40;
    pub const FRONT_RIGHT_OF_CENTER: u32 = 0x80;
    pub const BACK_CENTER: u32 = 0x100;
    pub const SIDE_LEFT: u32 = 0x200;
    pub const SIDE_RIGHT: u32 = 0x400;

    /// One speaker in front.
    pub const MONO: SpeakerLayout = SpeakerLayout(Self::FRONT_CENTER);
    /// Front left and right.
    pub const STEREO: SpeakerLayout = SpeakerLayout(Self::FRONT_LEFT | Self::FRONT_RIGHT);
    /// Stereo, center, low frequency, back left and right.
    pub const SURROUND_5_1: SpeakerLayout = SpeakerLayout(0x3f);
    /// 5.1 and side left and right: the most the guest plays.
    pub const SURROUND_7_1: SpeakerLayout = SpeakerLayout(0x63f);

    /// The speakers `mask` names, as it is.
    pub const fn from_mask(mask: u32) -> SpeakerLayout {
        SpeakerLayout(mask)
    }

    pub const fn mask(self) -> u32 {
        self.0
    }

    /// Channels in a frame: one for each speaker.
    pub const fn channels(self) -> usize {
        self.0.count_ones() as usize
    }

    /// Each speaker's bit, in the order its sample has in a frame.
    pub fn speakers(self) -> impl Iterator<Item = u32> {
        (0..32)
            .map(|bit| 1u32 << bit)
            .filter(move |b| self.0 & b != 0)
    }

    /// The speakers of a device that says only how many channels it has: mono, stereo, 5.1
    /// and 7.1 by their usual layouts, any other count the speakers of the lowest bits.
    pub fn positional(channels: u16) -> SpeakerLayout {
        match channels {
            1 => Self::MONO,
            2 => Self::STEREO,
            6 => Self::SURROUND_5_1,
            8 => Self::SURROUND_7_1,
            n if n >= 32 => SpeakerLayout(u32::MAX),
            n => SpeakerLayout((1u32 << n) - 1),
        }
    }

    /// The layout the guest's outputs play for a device with `device`'s speakers: those of
    /// them within 7.1, which is as far as Android's mixer goes. Stereo when the device has no
    /// front left and right (mono, or a layout not known): the host then mixes stereo down,
    /// and a device with fewer than two front speakers gains nothing from more channels.
    pub fn for_guest(device: SpeakerLayout) -> SpeakerLayout {
        let within = device.0 & Self::SURROUND_7_1.0;
        if within & Self::STEREO.0 != Self::STEREO.0 {
            Self::STEREO
        } else {
            SpeakerLayout(within)
        }
    }

    /// Whether the guest may open an output with this layout: front left and right, and
    /// nothing past 7.1.
    pub fn is_guest_layout(self) -> bool {
        self.0 & !Self::SURROUND_7_1.0 == 0 && self.0 & Self::STEREO.0 == Self::STEREO.0
    }
}

/// How much sound the host queues before it starts playing, and again after the queue ran
/// dry: 40 ms. The guest sends 20 ms at a time on its own clock, so a delivery may come up to
/// one burst late from the guest's scheduling alone, and the host's own thread may wake one
/// Windows timer tick (15.6 ms) late. 40 ms covers both with a little to spare, and keeps the
/// whole path (the guest's mixer, this queue and the device) near 100 ms, under the point
/// where a click and its sound feel apart.
pub const TARGET_BUFFER_FRAMES: usize = (SAMPLE_RATE as usize) * 40 / 1000;

/// The most the queue holds: twice the target. The guest's clock and the device's drift
/// apart by a few frames a second; when the queue reaches this, the oldest sound goes and the
/// queue is back at the target, so the delay never grows past 80 ms.
pub const MAX_BUFFER_FRAMES: usize = TARGET_BUFFER_FRAMES * 2;

/// The largest AudioPcm the host takes, in frames: one second. The guest sends 20 ms.
pub const MAX_PCM_FRAMES: usize = SAMPLE_RATE as usize;

/// How long the host waits for the guest's Hello and its AudioOutputOpen.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(5);

/// What happened to the sound of one stream, for the log.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BufferStats {
    /// Frames of silence played because the queue was empty while the stream played.
    pub underrun_frames: u64,
    /// Frames dropped because the queue was full.
    pub dropped_frames: u64,
    /// Frames of silence put in for frames the guest skipped (its own underruns).
    pub gap_frames: u64,
    /// Frames the guest sent.
    pub received_frames: u64,
    /// The largest magnitude of any sample the guest sent, out of 32768. The guest sends at
    /// full scale whatever the guest's media volume is, so this is how loud the app itself
    /// played: the host's own volume is the only one applied after it.
    pub peak: u16,
}

/// A stretch of one stream's queued sound: the guest's own bytes, where they came (in memory
/// both sides map, when the connection has some), or silence for frames the guest skipped.
#[derive(Debug)]
enum Stretch {
    /// Whole frames of little-endian 16-bit samples, one for each speaker of the queue's
    /// layout, of which those from `at` (a byte offset) are still to play.
    Sound { bytes: Bytes, at: usize },
    /// So many frames of silence.
    Silence(usize),
}

impl Stretch {
    /// The frames still to play, with `frame_bytes` bytes in a frame.
    fn frames(&self, frame_bytes: usize) -> usize {
        match self {
            Stretch::Sound { bytes, at } => (bytes.len() - at) / frame_bytes,
            Stretch::Silence(frames) => *frames,
        }
    }
}

/// The host's queue of one stream's sound, in the guest's format.
///
/// Sound goes in at the guest's pace ([`JitterBuffer::push_bytes`]) and comes out at the
/// device's ([`JitterBuffer::pull`], or frame by frame for a [`Renderer`]). It starts playing
/// once it holds [`JitterBuffer::target`] frames, and after it runs dry it waits to hold that
/// many again, so one late delivery costs one short silence instead of a crackle on every burst
/// after it.
///
/// The queue keeps the guest's bytes as they came, not a copy of them: each sample is read once,
/// when the device's sound is made from it.
#[derive(Debug)]
pub struct JitterBuffer {
    /// The speakers of each frame.
    layout: SpeakerLayout,
    stretches: VecDeque<Stretch>,
    /// The frames queued.
    queued: usize,
    target_frames: usize,
    max_frames: usize,
    /// Whether the stream was started and not paused or put in standby.
    playing: bool,
    /// Whether the queue reached the target since it last ran dry.
    primed: bool,
    /// The position of the frame after the last one received, once one was.
    next_position: Option<u64>,
    /// The frames of the device's current pull still to come from the queue, and those after
    /// them that are silence.
    pulling: (usize, usize),
    stats: BufferStats,
}

/// How many streams were started and not paused, put in standby or closed.
static PLAYING: AtomicUsize = AtomicUsize::new(0);

/// Whether this process plays any sound of the guest's now.
pub fn plays() -> bool {
    PLAYING.load(Ordering::Relaxed) != 0
}

impl Default for JitterBuffer {
    fn default() -> Self {
        JitterBuffer::new(TARGET_BUFFER_FRAMES, MAX_BUFFER_FRAMES)
    }
}

impl JitterBuffer {
    /// A queue of stereo sound that starts playing at `target_frames` and holds at most
    /// `max_frames` (at least the target).
    pub fn new(target_frames: usize, max_frames: usize) -> JitterBuffer {
        JitterBuffer::for_layout(SpeakerLayout::STEREO, target_frames, max_frames)
    }

    /// A queue of sound with `layout`'s speakers, as [`JitterBuffer::new`].
    pub fn for_layout(
        layout: SpeakerLayout,
        target_frames: usize,
        max_frames: usize,
    ) -> JitterBuffer {
        JitterBuffer {
            layout,
            stretches: VecDeque::new(),
            queued: 0,
            target_frames,
            max_frames: max_frames.max(target_frames),
            playing: false,
            primed: false,
            next_position: None,
            pulling: (0, 0),
            stats: BufferStats::default(),
        }
    }

    /// The speakers of each frame.
    pub fn layout(&self) -> SpeakerLayout {
        self.layout
    }

    /// Samples in one frame: one for each speaker, at most [`MAX_CHANNELS`].
    fn channels(&self) -> usize {
        self.layout.channels().clamp(1, MAX_CHANNELS)
    }

    /// Bytes in one frame: a 16-bit sample for each speaker.
    pub fn frame_bytes(&self) -> usize {
        self.channels() * 2
    }

    /// The frames queued before playing starts.
    pub fn target(&self) -> usize {
        self.target_frames
    }

    /// The frames queued now.
    pub fn buffered_frames(&self) -> usize {
        self.queued
    }

    /// What happened so far.
    pub fn stats(&self) -> BufferStats {
        self.stats
    }

    /// Whether the stream plays (started, and not paused or in standby).
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Queues a copy of `pcm`, as [`JitterBuffer::push_bytes`] queues bytes.
    pub fn push(&mut self, position: u64, pcm: &[u8]) -> bool {
        self.push_bytes(position, Bytes::copy_from_slice(pcm))
    }

    /// Queues the frames of `pcm` (whole frames of little-endian 16-bit samples, one for each
    /// speaker), which start at `position` in the stream, keeping the bytes themselves. Frames the guest skipped
    /// since the last push become silence; frames it sends again are dropped. Returns false,
    /// queuing nothing, when `pcm` is not whole frames.
    pub fn push_bytes(&mut self, position: u64, pcm: Bytes) -> bool {
        let frame_bytes = self.frame_bytes();
        if pcm.len() % frame_bytes != 0 {
            return false;
        }
        let frames = pcm.len() / frame_bytes;
        let mut skip = 0usize;
        if let Some(next) = self.next_position {
            if position > next {
                // The guest skipped frames: keep the timeline with silence, but never more
                // than the queue can hold.
                let gap = ((position - next) as usize).min(self.max_frames);
                self.stretches.push_back(Stretch::Silence(gap));
                self.queued += gap;
                self.stats.gap_frames += gap as u64;
            } else if position < next {
                // Frames already queued, sent again.
                skip = ((next - position) as usize).min(frames);
            }
        }
        self.stats.received_frames += frames as u64;
        let end = position + frames as u64;
        self.next_position = Some(self.next_position.map_or(end, |next| next.max(end)));
        let at = skip * frame_bytes;
        let mut peak = self.stats.peak;
        for sample in pcm[at..].chunks_exact(2) {
            peak = peak.max(i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs());
        }
        self.stats.peak = peak;
        if at < pcm.len() {
            self.queued += frames - skip;
            self.stretches.push_back(Stretch::Sound { bytes: pcm, at });
        }
        if self.queued > self.max_frames {
            let drop = self.queued - self.target_frames;
            self.drop_frames(drop);
            self.stats.dropped_frames += drop as u64;
        }
        if self.queued >= self.target_frames {
            self.primed = true;
        }
        true
    }

    /// Drops the oldest `count` frames; the bytes of a stretch go once none of it is left.
    fn drop_frames(&mut self, mut count: usize) {
        let frame_bytes = self.frame_bytes();
        while count > 0 {
            let Some(first) = self.stretches.front_mut() else {
                break;
            };
            let frames = first.frames(frame_bytes);
            if frames <= count {
                count -= frames;
                self.queued -= frames;
                self.stretches.pop_front();
                continue;
            }
            match first {
                Stretch::Sound { at, .. } => *at += count * frame_bytes,
                Stretch::Silence(left) => *left -= count,
            }
            self.queued -= count;
            count = 0;
        }
    }

    /// The oldest queued frame, taken from the queue: a sample for each speaker, then zeros.
    fn take_frame(&mut self) -> [i16; MAX_CHANNELS] {
        let channels = self.channels();
        let frame_bytes = channels * 2;
        loop {
            let Some(first) = self.stretches.front_mut() else {
                return [0; MAX_CHANNELS];
            };
            let frame = match first {
                Stretch::Silence(0) => None,
                Stretch::Silence(left) => {
                    *left -= 1;
                    Some([0; MAX_CHANNELS])
                }
                Stretch::Sound { bytes, at } if *at + frame_bytes <= bytes.len() => {
                    let b = &bytes[*at..*at + frame_bytes];
                    *at += frame_bytes;
                    let mut frame = [0; MAX_CHANNELS];
                    for (slot, sample) in frame.iter_mut().zip(b.chunks_exact(2)) {
                        *slot = i16::from_le_bytes([sample[0], sample[1]]);
                    }
                    Some(frame)
                }
                Stretch::Sound { .. } => None,
            };
            if first.frames(frame_bytes) == 0 {
                self.stretches.pop_front();
            }
            if let Some(frame) = frame {
                self.queued -= 1;
                return frame;
            }
        }
    }

    /// Starts a pull of `wanted` frames, which [`JitterBuffer::next_frame`] then gives one by
    /// one: as many as the queue holds come from it, and the rest are silence. Whatever the
    /// queue cannot give is counted as an underrun once, here, and the queue waits for the
    /// target again.
    fn start_pull(&mut self, wanted: usize) {
        if !self.playing || !self.primed {
            self.pulling = (0, wanted);
            return;
        }
        let have = self.queued.min(wanted);
        self.pulling = (have, wanted - have);
        if have < wanted {
            self.stats.underrun_frames += (wanted - have) as u64;
            self.primed = false;
        }
    }

    /// The next frame of the pull [`JitterBuffer::start_pull`] started.
    fn next_frame(&mut self) -> [i16; MAX_CHANNELS] {
        match self.pulling {
            (0, silent) => {
                self.pulling.1 = silent.saturating_sub(1);
                [0; MAX_CHANNELS]
            }
            (from_queue, _) => {
                self.pulling.0 = from_queue - 1;
                self.take_frame()
            }
        }
    }

    /// Fills `out` (interleaved, a sample for each speaker) with the next frames to play.
    /// Whatever the queue cannot give is silence; this never waits.
    pub fn pull(&mut self, out: &mut [i16]) {
        let channels = self.channels();
        self.start_pull(out.len() / channels);
        for frame in out.chunks_exact_mut(channels) {
            frame.copy_from_slice(&self.next_frame()[..channels]);
        }
    }

    /// Whether it plays from now on, which [`plays`] goes by.
    fn play(&mut self, playing: bool) {
        match (std::mem::replace(&mut self.playing, playing), playing) {
            (false, true) => PLAYING.fetch_add(1, Ordering::Relaxed),
            (true, false) => PLAYING.fetch_sub(1, Ordering::Relaxed),
            _ => 0,
        };
    }

    /// Plays what is queued and what comes.
    pub fn start(&mut self) {
        self.play(true);
    }

    /// Keeps what is queued but plays nothing.
    pub fn pause(&mut self) {
        self.play(false);
    }

    /// Drops what is queued. The next push starts a new timeline.
    pub fn flush(&mut self) {
        self.stretches.clear();
        self.queued = 0;
        self.pulling = (0, 0);
        self.primed = false;
        self.next_position = None;
    }

    /// Drops what is queued and plays nothing.
    pub fn standby(&mut self) {
        self.flush();
        self.play(false);
    }
}

impl Drop for JitterBuffer {
    fn drop(&mut self) {
        self.play(false);
    }
}

/// A [`JitterBuffer`] shared between the thread that receives the stream and the device's.
#[derive(Debug, Clone, Default)]
pub struct SharedBuffer(Arc<Mutex<JitterBuffer>>);

impl SharedBuffer {
    pub fn new(buffer: JitterBuffer) -> SharedBuffer {
        SharedBuffer(Arc::new(Mutex::new(buffer)))
    }

    /// The queue. A thread that panicked while holding it left it usable.
    pub fn lock(&self) -> MutexGuard<'_, JitterBuffer> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// How the device takes each sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleType {
    /// 32-bit float, -1.0 to 1.0.
    F32,
    /// Signed 16-bit.
    I16,
}

/// The format the output device plays, which the [`Renderer`] converts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub sample: SampleType,
}

impl DeviceFormat {
    /// Bytes in one frame.
    pub fn bytes_per_frame(&self) -> usize {
        self.channels as usize
            * match self.sample {
                SampleType::F32 => 4,
                SampleType::I16 => 2,
            }
    }
}

/// Converts the guest's 16-bit 48 kHz sound, with the speakers of its queue's layout, into the
/// device's format as the device asks for it: to its rate (linear interpolation), its speakers
/// and its sample type. Each speaker of the sound goes to the same speaker of the device. A
/// speaker the device lacks is folded into the nearest ones it has (see [`mix_matrix`]), so no
/// sound is lost; a speaker of the device the sound lacks is silent. A device with a single
/// channel gets the mean of every speaker but the low frequency one. It reads the guest's samples where the queue keeps them and writes the device's straight
/// into the device's buffer, so the sound is copied nowhere between them.
#[derive(Debug)]
pub struct Renderer {
    format: DeviceFormat,
    source: SharedBuffer,
    /// The source's channels in a frame.
    source_channels: usize,
    /// For each device channel, the weight of each source channel.
    matrix: Vec<[f32; MAX_CHANNELS]>,
    /// The source frames being interpolated between.
    previous: [i16; MAX_CHANNELS],
    next: [i16; MAX_CHANNELS],
    /// How far the output is from `previous` toward `next`, in units of 1/device rate.
    phase: u64,
    /// The frames of the current pull from the queue still to be used.
    pull_left: usize,
}

/// Frames the renderer takes from the queue at a time: 5 ms.
const PULL_FRAMES: usize = (SAMPLE_RATE as usize) / 200;

/// The weight of a speaker shared between two others: -3 dB each, so its power stays the
/// same.
const HALF_POWER: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// The device speakers a source speaker the device lacks goes to, and each one's weight.
fn fold(speaker: u32, device: SpeakerLayout) -> Vec<(u32, f32)> {
    use SpeakerLayout as S;
    let has = |s: u32| device.mask() & s != 0;
    let first = |options: &[u32]| options.iter().copied().find(|&s| has(s));
    let pair = |pairs: &[(u32, u32)]| {
        pairs
            .iter()
            .find(|(l, r)| has(*l) && has(*r))
            .map(|&(l, r)| vec![(l, HALF_POWER), (r, HALF_POWER)])
    };
    let front = || pair(&[(S::FRONT_LEFT, S::FRONT_RIGHT)]);
    let folded = match speaker {
        S::FRONT_LEFT => first(&[S::FRONT_CENTER]).map(|s| vec![(s, 1.0)]),
        S::FRONT_RIGHT => first(&[S::FRONT_CENTER]).map(|s| vec![(s, 1.0)]),
        S::FRONT_CENTER => front(),
        // Low frequencies come from every speaker, at half the level of the front pair.
        S::LOW_FREQUENCY => pair(&[(S::FRONT_LEFT, S::FRONT_RIGHT)])
            .map(|v| v.into_iter().map(|(s, _)| (s, 0.5)).collect()),
        S::BACK_LEFT => first(&[S::SIDE_LEFT, S::FRONT_LEFT]).map(|s| vec![(s, 1.0)]),
        S::BACK_RIGHT => first(&[S::SIDE_RIGHT, S::FRONT_RIGHT]).map(|s| vec![(s, 1.0)]),
        S::SIDE_LEFT => first(&[S::BACK_LEFT, S::FRONT_LEFT]).map(|s| vec![(s, 1.0)]),
        S::SIDE_RIGHT => first(&[S::BACK_RIGHT, S::FRONT_RIGHT]).map(|s| vec![(s, 1.0)]),
        S::FRONT_LEFT_OF_CENTER => first(&[S::FRONT_LEFT]).map(|s| vec![(s, 1.0)]),
        S::FRONT_RIGHT_OF_CENTER => first(&[S::FRONT_RIGHT]).map(|s| vec![(s, 1.0)]),
        S::BACK_CENTER => pair(&[
            (S::BACK_LEFT, S::BACK_RIGHT),
            (S::SIDE_LEFT, S::SIDE_RIGHT),
            (S::FRONT_LEFT, S::FRONT_RIGHT),
        ]),
        _ => front(),
    };
    // A device with none of those speakers: its first one.
    folded.unwrap_or_else(|| {
        device
            .speakers()
            .next()
            .map(|s| vec![(s, 1.0)])
            .unwrap_or_default()
    })
}

/// For each of the device's `channels` channels (with `device`'s speakers, lowest bit first),
/// the weight of each channel of sound with `source`'s speakers.
pub fn mix_matrix(
    source: SpeakerLayout,
    device: SpeakerLayout,
    channels: usize,
) -> Vec<[f32; MAX_CHANNELS]> {
    let mut matrix = vec![[0.0f32; MAX_CHANNELS]; channels];
    let sources: Vec<u32> = source.speakers().take(MAX_CHANNELS).collect();
    if channels == 1 {
        let heard: Vec<usize> = (0..sources.len())
            .filter(|&i| sources[i] != SpeakerLayout::LOW_FREQUENCY)
            .collect();
        for &i in &heard {
            matrix[0][i] = 1.0 / heard.len() as f32;
        }
        return matrix;
    }
    let targets: Vec<u32> = device.speakers().take(channels).collect();
    let index_of = |speaker: u32| targets.iter().position(|&s| s == speaker);
    for (i, &speaker) in sources.iter().enumerate() {
        if let Some(d) = index_of(speaker) {
            matrix[d][i] += 1.0;
            continue;
        }
        let device_heard = SpeakerLayout::from_mask(targets.iter().fold(0, |m, s| m | s));
        for (to, weight) in fold(speaker, device_heard) {
            if let Some(d) = index_of(to) {
                matrix[d][i] += weight;
            }
        }
    }
    matrix
}

impl Renderer {
    /// A renderer for `format` playing what `source` holds, on a device whose channels are
    /// the usual speakers for their count ([`SpeakerLayout::positional`]). Fails for a format
    /// it cannot play: no channels or no rate.
    pub fn new(format: DeviceFormat, source: SharedBuffer) -> Result<Renderer, String> {
        Renderer::with_speakers(format, SpeakerLayout::positional(format.channels), source)
    }

    /// A renderer for `format`, whose channels are `speakers`, lowest bit first, playing what
    /// `source` holds. A channel past the speakers' count is silent.
    pub fn with_speakers(
        format: DeviceFormat,
        speakers: SpeakerLayout,
        source: SharedBuffer,
    ) -> Result<Renderer, String> {
        if format.channels == 0 || format.sample_rate == 0 {
            return Err(format!(
                "the output device's format has {} channels at {} Hz, which cannot be played",
                format.channels, format.sample_rate
            ));
        }
        let layout = source.lock().layout();
        let source_channels = layout.channels().clamp(1, MAX_CHANNELS);
        Ok(Renderer {
            format,
            source,
            source_channels,
            matrix: mix_matrix(layout, speakers, usize::from(format.channels)),
            previous: [0; MAX_CHANNELS],
            next: [0; MAX_CHANNELS],
            phase: 0,
            pull_left: 0,
        })
    }

    /// The device format this renders.
    pub fn format(&self) -> DeviceFormat {
        self.format
    }

    fn next_source_frame(pull_left: &mut usize, queue: &mut JitterBuffer) -> [i16; MAX_CHANNELS] {
        if *pull_left == 0 {
            // In pieces no larger than a few milliseconds, so the queue does not lose its
            // margin all at once.
            queue.start_pull(PULL_FRAMES);
            *pull_left = PULL_FRAMES;
        }
        *pull_left -= 1;
        queue.next_frame()
    }

    /// Fills `out` with whole frames of the device's format. Bytes past the last whole frame
    /// are left as they are.
    pub fn render(&mut self, out: &mut [u8]) {
        let frame_bytes = self.format.bytes_per_frame();
        let rate = self.format.sample_rate as u64;
        let source = self.source.clone();
        let mut queue = source.lock();
        let mut sound = [0.0f32; MAX_CHANNELS];
        for frame in out.chunks_exact_mut(frame_bytes) {
            let t = self.phase as f32 / rate as f32;
            for (c, value) in sound.iter_mut().enumerate().take(self.source_channels) {
                let a = f32::from(self.previous[c]);
                let b = f32::from(self.next[c]);
                *value = if self.phase == 0 { a } else { a + (b - a) * t };
            }
            self.write_frame(frame, &sound);
            self.phase += SAMPLE_RATE as u64;
            while self.phase >= rate {
                self.phase -= rate;
                self.previous = self.next;
                self.next = Self::next_source_frame(&mut self.pull_left, &mut queue);
            }
        }
    }

    fn write_frame(&self, frame: &mut [u8], sound: &[f32; MAX_CHANNELS]) {
        for (channel, weights) in self.matrix.iter().enumerate() {
            let value: f32 = weights
                .iter()
                .zip(sound.iter())
                .take(self.source_channels)
                .map(|(w, s)| w * s)
                .sum();
            match self.format.sample {
                SampleType::F32 => {
                    let v = (value / 32768.0).to_le_bytes();
                    frame[channel * 4..channel * 4 + 4].copy_from_slice(&v);
                }
                SampleType::I16 => {
                    let v = (value.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes();
                    frame[channel * 2..channel * 2 + 2].copy_from_slice(&v);
                }
            }
        }
    }
}

/// One stream playing on the output device. Dropping it stops the playback and lets the
/// device go idle.
pub trait Playback: Send {
    /// The device's own delay, in frames at the guest's rate, when known.
    fn device_frames(&self) -> u32 {
        0
    }
}

/// Takes what the capture device records: whole frames of the guest's format (48 kHz, stereo,
/// little-endian 16-bit). It runs on the device's thread and never waits.
pub type CaptureSink = Box<dyn FnMut(&[u8]) + Send>;

/// One stream recording from the capture device. Dropping it stops the recording and closes
/// the device.
pub trait Recording: Send {
    /// The device's own delay, in frames at the guest's rate, when known.
    fn device_frames(&self) -> u32 {
        0
    }
}

/// The host's output and capture devices.
pub trait AudioDevice: Send + Sync {
    /// Starts playing what `source` holds on the user's default output device, following it
    /// when the user picks another. `name` names the stream in the log.
    fn play(&self, name: &str, source: SharedBuffer) -> Result<Box<dyn Playback>, String>;

    /// Opens the user's default capture device and hands what it records to `sink` until the
    /// returned recording is dropped. Fails, with the reason in words, when the host lets no
    /// program record (the user turned the microphone off in the privacy settings) or has no
    /// capture device.
    fn record(&self, name: &str, sink: CaptureSink) -> Result<Box<dyn Recording>, String> {
        let _ = (name, sink);
        Err("this host has no capture device".into())
    }

    /// The speakers of the user's default output device. Stereo on a host that cannot read
    /// them.
    fn output_speakers(&self) -> SpeakerLayout {
        SpeakerLayout::STEREO
    }

    /// Calls `changed` with the default output device's speakers each time the host reports
    /// that the default device or its format changed, until the returned watch is dropped. The
    /// host's own report of the change, never a timer. A host that cannot read the speakers
    /// has nothing to report: its watch never calls.
    fn watch_output(&self, changed: SpeakerSink) -> Result<Box<dyn OutputWatch>, String> {
        let _ = changed;
        Ok(Box::new(NoOutputChanges))
    }
}

/// Takes the default output device's speakers each time they may have changed.
pub type SpeakerSink = Box<dyn Fn(SpeakerLayout) + Send + Sync>;

/// A watch of the default output device; dropping it ends it.
pub trait OutputWatch: Send {}

/// The watch of a host that cannot read its output device's speakers.
struct NoOutputChanges;

impl OutputWatch for NoOutputChanges {}

/// How one stream on the audio port ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEnd {
    /// The stream's name, as the guest gave it.
    pub name: String,
    pub stats: BufferStats,
    /// Why it ended, in words for the log.
    pub reason: String,
}

fn refuse_format(sample_rate: u32, channel_count: u32, format: i32) -> Option<String> {
    if sample_rate != SAMPLE_RATE
        || channel_count != u32::from(CHANNELS)
        || format != AudioSampleFormat::S16le as i32
    {
        return Some(format!(
            "the guest asked for {sample_rate} Hz, {channel_count} channels, sample format \
             {format}; the host takes only {SAMPLE_RATE} Hz, {CHANNELS} channels, 16-bit"
        ));
    }
    None
}

/// The speakers an output stream's format names, or why the host does not play it: a rate or
/// sample format other than the guest's, speakers past 7.1 or without front left and right,
/// or a channel count that is not one for each speaker. A mask of 0 is stereo.
pub fn output_layout(open: &AudioOutputOpen) -> Result<SpeakerLayout, String> {
    let layout = if open.channel_mask == 0 {
        SpeakerLayout::STEREO
    } else {
        SpeakerLayout::from_mask(open.channel_mask)
    };
    if open.sample_rate != SAMPLE_RATE || open.format != AudioSampleFormat::S16le as i32 {
        return Err(format!(
            "the guest asked for {} Hz, sample format {}; the host takes only {SAMPLE_RATE} Hz, \
             16-bit",
            open.sample_rate, open.format
        ));
    }
    if !layout.is_guest_layout() {
        return Err(format!(
            "the guest asked for the speakers {:#x}; the host plays front left and right and \
             at most the speakers of 7.1 ({:#x})",
            layout.mask(),
            SpeakerLayout::SURROUND_7_1.mask()
        ));
    }
    if open.channel_count as usize != layout.channels() {
        return Err(format!(
            "the guest asked for {} channels with the speakers {:#x}, which are {} channels",
            open.channel_count,
            layout.mask(),
            layout.channels()
        ));
    }
    Ok(layout)
}

fn stream_name(name: &str) -> String {
    if name.is_empty() {
        "unnamed".to_string()
    } else {
        name.chars().take(64).collect()
    }
}

/// Serves one connection on the audio port until the guest closes it: the handshake, then
/// either an output stream (its format, its sound and its state) or an input stream (its
/// format, then the capture device's sound sent back). What the guest sends never makes
/// this wait or panic: a bad message ends this stream, and nothing else. `log` takes lines
/// for the host's log.
pub fn serve_stream(
    connection: &mut dyn Connection,
    device: &dyn AudioDevice,
    build: &str,
    log: &dyn Fn(&str),
) -> Result<StreamEnd, String> {
    let local = local_hello(Role::Host, build);
    host_accept_open(connection, &local, Role::GuestAudio, OPEN_TIMEOUT)
        .map_err(|e| format!("audio stream refused: {e}"))?;
    match connection.recv(Some(OPEN_TIMEOUT)).map(|f| decode(&f)) {
        Ok(Ok(Envelope {
            body: Some(Body::AudioOutputOpen(open)),
        })) => serve_output(connection, open, device, log),
        Ok(Ok(Envelope {
            body: Some(Body::AudioInputOpen(open)),
        })) => serve_input(connection, open, device, log),
        Ok(Ok(Envelope {
            body: Some(Body::AudioLayoutWatch(_)),
        })) => serve_layout(connection, device, log),
        Ok(_) => {
            connection.close();
            Err("the audio stream did not start with its format".into())
        }
        Err(e) => Err(format!("the audio stream ended before its format: {e}")),
    }
}

/// What a layout watch sent last, and where it sends.
struct LayoutSender {
    sent: Option<SpeakerLayout>,
    out: Box<dyn FrameSender>,
    failed: bool,
}

impl LayoutSender {
    /// Sends the guest's layout for a device with `device`'s speakers, unless it is the one
    /// sent last.
    fn offer(&mut self, device: SpeakerLayout) {
        let layout = SpeakerLayout::for_guest(device);
        if self.failed || self.sent == Some(layout) {
            return;
        }
        let frame = encode(&Envelope {
            body: Some(Body::AudioOutputLayout(AudioOutputLayout {
                channel_mask: layout.mask(),
            })),
        });
        match self.out.send(&frame) {
            Ok(()) => self.sent = Some(layout),
            // The connection is gone; the thread that serves it notices on its own.
            Err(_) => self.failed = true,
        }
    }
}

/// A layout watch: tells the guest's audio module the speakers its outputs play, now and
/// after each change of the default output device that changes them, until the guest closes
/// the connection. The device's own report of a change sends it; nothing here wakes on a
/// timer.
fn serve_layout(
    connection: &mut dyn Connection,
    device: &dyn AudioDevice,
    log: &dyn Fn(&str),
) -> Result<StreamEnd, String> {
    let name = "layout".to_string();
    let Some(out) = connection.try_clone_sender() else {
        connection.close();
        return Err("the audio port's connection cannot carry a layout watch".into());
    };
    let sender = Arc::new(Mutex::new(LayoutSender {
        sent: None,
        out,
        failed: false,
    }));
    // The watch starts before the first look, so a change between the two is not missed.
    let watch = {
        let sender = Arc::clone(&sender);
        device.watch_output(Box::new(move |speakers| {
            sender
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .offer(speakers)
        }))
    };
    let watch = match watch {
        Ok(watch) => watch,
        Err(e) => {
            connection.close();
            return Err(format!(
                "the output device's speakers cannot be watched: {e}"
            ));
        }
    };
    let now = device.output_speakers();
    sender.lock().unwrap_or_else(|e| e.into_inner()).offer(now);
    log(&format!(
        "audio layout watch opened: the guest plays {:#x}",
        SpeakerLayout::for_guest(now).mask()
    ));
    // The guest sends nothing more; this only waits for it to close.
    let reason = loop {
        match connection.recv(None) {
            Ok(frame) => match decode(&frame) {
                Ok(Envelope { body: Some(other) }) => log(&format!(
                    "audio layout watch: ignored a message that is not for it ({})",
                    body_name(&other)
                )),
                Ok(Envelope { body: None }) => {}
                Err(e) => break e.to_string(),
            },
            Err(TransportError::Timeout) => {}
            Err(TransportError::Closed) => break "the guest closed it".to_string(),
            Err(e) => break e.to_string(),
        }
    };
    drop(watch);
    connection.close();
    log(&format!("audio layout watch closed ({reason})"));
    Ok(StreamEnd {
        name,
        stats: BufferStats::default(),
        reason,
    })
}

/// How long the input stream waits for the capture device before it looks at the connection.
const INPUT_POLL: Duration = Duration::from_millis(10);

/// The recorded pieces the host holds while the connection does not take them: about half a
/// second of the 10 ms pieces a shared-mode device delivers. Past this the newest is dropped,
/// so the capture device never waits.
const INPUT_QUEUE: usize = 50;

/// An input stream: opens the capture device for as long as the connection is open, and
/// sends each piece it records to the guest. A device that does not open is the guest's
/// error to report: the host says why in AudioInputOpened, closes the connection and goes on.
fn serve_input(
    connection: &mut dyn Connection,
    open: AudioInputOpen,
    device: &dyn AudioDevice,
    log: &dyn Fn(&str),
) -> Result<StreamEnd, String> {
    if let Some(why) = refuse_format(open.sample_rate, open.channel_count, open.format) {
        connection.close();
        return Err(why);
    }
    let name = stream_name(&open.name);
    // Where the connection has memory both sides map, the capture device's thread writes each
    // piece straight into it.
    if connection.shared_memory().is_some() {
        if let Some(sender) = connection.try_clone_sender() {
            return serve_input_shared(connection, sender, name, device, log);
        }
    }
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(INPUT_QUEUE);
    let dropped = Arc::new(AtomicU64::new(0));
    let sink: CaptureSink = {
        let dropped = Arc::clone(&dropped);
        Box::new(move |pcm: &[u8]| {
            let whole = pcm.len() / BYTES_PER_FRAME * BYTES_PER_FRAME;
            if whole == 0 {
                return;
            }
            if tx.try_send(pcm[..whole].to_vec()).is_err() {
                dropped.fetch_add((whole / BYTES_PER_FRAME) as u64, Ordering::Relaxed);
            }
        })
    };
    let recording = match device.record(&name, sink) {
        Ok(recording) => recording,
        Err(why) => {
            let _ = connection.send(&encode(&Envelope {
                body: Some(Body::AudioInputOpened(AudioInputOpened {
                    error: why.clone(),
                    device_frames: 0,
                })),
            }));
            connection.close();
            return Err(format!("audio input {name} did not open: {why}"));
        }
    };
    let device_frames = recording.device_frames();
    connection
        .send(&encode(&Envelope {
            body: Some(Body::AudioInputOpened(AudioInputOpened {
                error: String::new(),
                device_frames,
            })),
        }))
        .map_err(|e| format!("audio input {name}: {e}"))?;
    log(&format!("audio input {name} opened"));
    let mut position = 0u64;
    let mut stats = BufferStats::default();
    let reason = 'serve: loop {
        let mut pieces = Vec::new();
        match rx.recv_timeout(INPUT_POLL) {
            Ok(piece) => pieces.push(piece),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                break "the capture device stopped".to_string()
            }
        }
        pieces.extend(rx.try_iter());
        for data in pieces {
            let frames = (data.len() / BYTES_PER_FRAME) as u64;
            let pcm = AudioPcm {
                position,
                data: data.into(),
            };
            if let Err(e) = connection.send(&encode(&Envelope {
                body: Some(Body::AudioPcm(pcm)),
            })) {
                break 'serve e.to_string();
            }
            position += frames;
            stats.received_frames += frames;
        }
        // The guest sends nothing more on an input stream; this only notices it closing.
        match connection.recv(Some(Duration::from_millis(1))) {
            Ok(frame) => match decode(&frame) {
                Ok(Envelope { body: Some(other) }) => log(&format!(
                    "audio input {name}: ignored a message that is not for an input stream ({})",
                    body_name(&other)
                )),
                Ok(Envelope { body: None }) => {}
                Err(e) => break e.to_string(),
            },
            Err(TransportError::Timeout) => {}
            Err(TransportError::Closed) => break "the guest closed it".to_string(),
            Err(e) => break e.to_string(),
        }
    };
    // The capture device closes before the connection does, so it is open only while the
    // guest's stream is.
    drop(recording);
    connection.close();
    // What was recorded and not yet sent when the stream ended.
    let unsent: usize = rx
        .try_iter()
        .map(|piece| piece.len() / BYTES_PER_FRAME)
        .sum();
    stats.dropped_frames = dropped.load(Ordering::Relaxed) + unsent as u64;
    log(&format!(
        "audio input {name} closed ({reason}): {} frames sent, {} dropped, device delay \
         {device_frames} frames",
        stats.received_frames, stats.dropped_frames
    ));
    Ok(StreamEnd {
        name,
        stats,
        reason,
    })
}

/// An input stream whose connection has memory both sides map: the capture device's thread
/// encodes each piece it records around the device's own buffer and writes it from there into
/// that memory, so the sound is copied once on its way to the guest, and nothing on the host
/// queues it. A piece the guest has no room for is dropped, so the device never waits. This
/// thread sleeps on the connection until the guest closes it, or until the device stops, which
/// closes it.
fn serve_input_shared(
    connection: &mut dyn Connection,
    mut sender: Box<dyn dsx_transport::FrameSender>,
    name: String,
    device: &dyn AudioDevice,
    log: &dyn Fn(&str),
) -> Result<StreamEnd, String> {
    /// Ends the wait for the guest once the capture device has stopped and dropped its sink.
    struct Stopped(
        Option<dsx_transport::Closer>,
        Arc<std::sync::atomic::AtomicBool>,
    );
    impl Drop for Stopped {
        fn drop(&mut self) {
            self.1.store(true, Ordering::SeqCst);
            if let Some(closer) = self.0.take() {
                closer.close();
            }
        }
    }
    let opened = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let sent = Arc::new(AtomicU64::new(0));
    let dropped = Arc::new(AtomicU64::new(0));
    let closer = connection.closer().ok();
    let sink: CaptureSink = {
        let (opened, sent, dropped) =
            (Arc::clone(&opened), Arc::clone(&sent), Arc::clone(&dropped));
        let watch = Stopped(closer, Arc::clone(&stopped));
        let mut position = 0u64;
        Box::new(move |pcm: &[u8]| {
            let _ = &watch;
            let whole = pcm.len() / BYTES_PER_FRAME * BYTES_PER_FRAME;
            let frames = (whole / BYTES_PER_FRAME) as u64;
            // Before the guest heard the stream opened, a piece would come before that answer.
            if frames == 0 || !opened.load(Ordering::SeqCst) {
                dropped.fetch_add(frames, Ordering::Relaxed);
                return;
            }
            let went = with_borrowed(&pcm[..whole], |data| {
                let parts = encode_parts(&Envelope {
                    body: Some(Body::AudioPcm(AudioPcm { position, data })),
                });
                sender.try_send_parts(&parts.slices())
            });
            match went {
                Ok(true) => {
                    position += frames;
                    sent.fetch_add(frames, Ordering::Relaxed);
                }
                // The guest has no room: the piece goes, and the device goes on.
                Ok(false) | Err(_) => {
                    dropped.fetch_add(frames, Ordering::Relaxed);
                }
            }
        })
    };
    let recording = match device.record(&name, sink) {
        Ok(recording) => recording,
        Err(why) => {
            let _ = connection.send(&encode(&Envelope {
                body: Some(Body::AudioInputOpened(AudioInputOpened {
                    error: why.clone(),
                    device_frames: 0,
                })),
            }));
            connection.close();
            return Err(format!("audio input {name} did not open: {why}"));
        }
    };
    let device_frames = recording.device_frames();
    connection
        .send(&encode(&Envelope {
            body: Some(Body::AudioInputOpened(AudioInputOpened {
                error: String::new(),
                device_frames,
            })),
        }))
        .map_err(|e| format!("audio input {name}: {e}"))?;
    opened.store(true, Ordering::SeqCst);
    log(&format!("audio input {name} opened"));
    // The guest sends nothing more on an input stream; this only hears it close.
    let reason = loop {
        match connection.recv(None) {
            Ok(frame) => match decode(&frame) {
                Ok(Envelope { body: Some(other) }) => log(&format!(
                    "audio input {name}: ignored a message that is not for an input stream ({})",
                    body_name(&other)
                )),
                Ok(Envelope { body: None }) => {}
                Err(e) => break e.to_string(),
            },
            Err(TransportError::Timeout) => {}
            Err(TransportError::Closed) if stopped.load(Ordering::SeqCst) => {
                break "the capture device stopped".to_string()
            }
            Err(TransportError::Closed) => break "the guest closed it".to_string(),
            Err(e) => break e.to_string(),
        }
    };
    drop(recording);
    connection.close();
    let stats = BufferStats {
        received_frames: sent.load(Ordering::Relaxed),
        dropped_frames: dropped.load(Ordering::Relaxed),
        ..BufferStats::default()
    };
    log(&format!(
        "audio input {name} closed ({reason}): {} frames sent, {} dropped, device delay \
         {device_frames} frames",
        stats.received_frames, stats.dropped_frames
    ));
    Ok(StreamEnd {
        name,
        stats,
        reason,
    })
}

/// An output stream: plays what the guest sends while it is started.
fn serve_output(
    connection: &mut dyn Connection,
    open: AudioOutputOpen,
    device: &dyn AudioDevice,
    log: &dyn Fn(&str),
) -> Result<StreamEnd, String> {
    let layout = match output_layout(&open) {
        Ok(layout) => layout,
        Err(why) => {
            connection.close();
            return Err(why);
        }
    };
    let name = stream_name(&open.name);
    let source = SharedBuffer::new(JitterBuffer::for_layout(
        layout,
        TARGET_BUFFER_FRAMES,
        MAX_BUFFER_FRAMES,
    ));
    let frame_bytes = layout.channels() * 2;
    let mut playback: Option<Box<dyn Playback>> = None;
    let mut device_frames = 0;
    // The frames received when the stream last went idle, so each idle is logged once.
    let mut logged_frames = 0u64;
    let ready = AudioOutputReady {
        buffered_frames: TARGET_BUFFER_FRAMES as u32,
        device_frames,
    };
    connection
        .send(&encode(&Envelope {
            body: Some(Body::AudioOutputReady(ready)),
        }))
        .map_err(|e| format!("audio stream {name}: {e}"))?;
    log(&format!(
        "audio stream {name} opened with the speakers {:#x}",
        layout.mask()
    ));
    let reason = loop {
        // The sound stays where it came: in the memory both sides map, when the connection
        // has some, until the device has played it.
        let frame = match connection.recv_bytes(None) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => continue,
            Err(TransportError::Closed) => break "the guest closed it".to_string(),
            Err(e) => break e.to_string(),
        };
        let body = match decode_bytes(frame) {
            Ok(Envelope { body: Some(body) }) => body,
            Ok(Envelope { body: None }) => continue,
            Err(e) => break e.to_string(),
        };
        match body {
            Body::AudioPcm(pcm) => {
                if pcm.data.len() > MAX_PCM_FRAMES * frame_bytes {
                    break format!("a piece of {} bytes is too large", pcm.data.len());
                }
                if !source.lock().push_bytes(pcm.position, pcm.data.clone()) {
                    break format!("a piece of {} bytes is not whole frames", pcm.data.len());
                }
            }
            Body::AudioOutputControl(control) => {
                match AudioOutputCommand::try_from(control.command) {
                    Ok(AudioOutputCommand::Start) => {
                        source.lock().start();
                        if playback.is_none() {
                            match device.play(&name, source.clone()) {
                                Ok(p) => {
                                    device_frames = p.device_frames();
                                    playback = Some(p);
                                }
                                // The stream goes on, unheard, so the guest is never held up.
                                Err(e) => log(&format!("audio stream {name}: {e}")),
                            }
                        }
                    }
                    Ok(AudioOutputCommand::Pause) => source.lock().pause(),
                    Ok(AudioOutputCommand::Flush) => source.lock().flush(),
                    Ok(AudioOutputCommand::Standby) => {
                        let stats = {
                            let mut source = source.lock();
                            source.standby();
                            source.stats()
                        };
                        // The device goes idle until the next start.
                        playback = None;
                        // Once for each stretch of sound, whether or not a device played it.
                        if stats.received_frames > logged_frames {
                            logged_frames = stats.received_frames;
                            log(&format!(
                                "audio stream {name} is idle: {} frames received, peak {}",
                                stats.received_frames, stats.peak
                            ));
                        }
                    }
                    _ => log(&format!(
                        "audio stream {name}: unknown command {}",
                        control.command
                    )),
                }
            }
            other => log(&format!(
                "audio stream {name}: ignored a message that is not for the audio port ({})",
                body_name(&other)
            )),
        }
    };
    drop(playback);
    connection.close();
    let stats = source.lock().stats();
    log(&format!(
        "audio stream {name} closed ({reason}): {} frames received, peak {}, {} frames of \
         underrun, {} dropped, {} skipped by the guest, device delay {device_frames} frames",
        stats.received_frames,
        stats.peak,
        stats.underrun_frames,
        stats.dropped_frames,
        stats.gap_frames
    ));
    Ok(StreamEnd {
        name,
        stats,
        reason,
    })
}

fn body_name(body: &Body) -> &'static str {
    match body {
        Body::Hello(_) => "Hello",
        Body::AudioOutputOpen(_) => "AudioOutputOpen",
        Body::AudioOutputReady(_) => "AudioOutputReady",
        Body::AudioInputOpen(_) => "AudioInputOpen",
        Body::AudioPcm(_) => "AudioPcm",
        Body::AudioOutputControl(_) => "AudioOutputControl",
        Body::AudioLayoutWatch(_) => "AudioLayoutWatch",
        Body::AudioOutputLayout(_) => "AudioOutputLayout",
        _ => "another message",
    }
}

/// The streams that may play at once. Each one costs a thread, and a device stream while it
/// plays. The guest opens its shared output, one output for each app with a window (eight)
/// and the microphone's input, and the audio module's layout watch; more is a misbehaving
/// process in the guest.
pub const MAX_STREAMS: usize = 16;

/// Serves the audio port until `stop` is set: each connection is a stream, served on a
/// thread of its own by [`serve_stream`], so the platform's mixer sums them. A connection
/// past [`MAX_STREAMS`] is closed at once, and the streams already playing go on. A listener
/// that fails sleeps until it can accept again ([`dsx_transport::accept_wait::accept_until_stopped`]): for the
/// guest, until the guest changes; otherwise until one of its streams ends.
pub fn serve_port(
    listener: &mut dyn Listener,
    device: Arc<dyn AudioDevice>,
    build: &str,
    stop: &Stop,
    log: Arc<dyn Fn(&str) + Send + Sync>,
) {
    let active = Arc::new(AtomicUsize::new(0));
    let ended = dsx_transport::accept_wait::accept_until_stopped(
        listener,
        stop,
        |e| log(&format!("audio port: {e}")),
        |mut connection, hold| {
            if active.load(Ordering::SeqCst) >= MAX_STREAMS {
                log(&format!(
                    "audio port: refused a stream, {MAX_STREAMS} already play"
                ));
                connection.close();
                return;
            }
            active.fetch_add(1, Ordering::SeqCst);
            let device = Arc::clone(&device);
            let stream_log = Arc::clone(&log);
            let stream_active = Arc::clone(&active);
            let build = build.to_string();
            let spawned = thread::Builder::new()
                .name("audio-stream".into())
                .spawn(move || {
                    // Dropped after the connection, which gives back what it held first.
                    let _hold = hold;
                    let mut connection = connection;
                    if let Err(e) =
                        serve_stream(connection.as_mut(), &*device, &build, &*stream_log)
                    {
                        stream_log(&e);
                    }
                    stream_active.fetch_sub(1, Ordering::SeqCst);
                });
            if let Err(e) = spawned {
                // The connection went with the closure; the guest connects again.
                active.fetch_sub(1, Ordering::SeqCst);
                log(&format!("audio port: no thread for a stream: {e}"));
            }
        },
    );
    if let Err(e) = ended {
        log(&format!(
            "audio port: takes no more streams: none is open whose end could give back what it \
             lacks ({e})"
        ));
    }
}
