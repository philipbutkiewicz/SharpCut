//! Shared output on Linux through the PulseAudio protocol, which PipeWire also speaks.
//! ALSA cannot name the server's devices, nor tell that the server is gone.

use std::any::Any;
use std::collections::VecDeque;
use std::ffi::{CStr, OsString};
use std::io::{BufReader, ErrorKind, Read};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pollster::block_on;
use pulseaudio::protocol::stream::{BufferAttr, StreamFlags};
use pulseaudio::protocol::{
    self, AuthParams, AuthReply, ChannelMap, ChannelPosition, Command, CommandReply, DEFAULT_SINK,
    GetSinkInfo, MAX_VERSION, PlaybackLatency, PlaybackStreamParams, Prop, Props, ProtocolError,
    PulseError, SampleFormat, SampleSpec, SetClientNameReply, SinkInfo, SubscriptionMask,
    TagStructReader,
};
use pulseaudio::{AsPlaybackSource, Client, ClientError, PlaybackStream, cookie_path_from_env};
use sharpcut_media::adec::AudioFormat;

use super::{
    AudioFeed, BitDepth, DeviceInfo, Failed, Lost, OpenedAudio, Renderer, Seen, Shared,
    resolve_device,
};
use crate::messages::MessageKey;

const APP_NAME: &CStr = c"SharpCut";
/// What the server stands in with when it has no output, so that streams have somewhere to go.
const DUMMY_SINK: &CStr = c"auto_null";
const APP_ID: &CStr = c"co.conflagrate.sharpcut";
/// The server asks for this much at a time and holds twice as much.
const PERIODS_PER_SEC: u32 = 50;
const TIMING_INTERVAL: Duration = Duration::from_millis(100);
/// While the server is about to play, or too busy to take a connection.
const SHORT_WAIT: Duration = Duration::from_millis(10);
/// Together longer than the longest cycle of PipeWire, 8192 samples.
const TIMING_POLLS: usize = 10;
const COOKIE_LENGTH: usize = 256;
const SAMPLE_BYTES: usize = size_of::<f32>();

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Where libpulse looks too. A server on the network is skipped, the client has no way to it.
fn socket_paths(var: impl Fn(&str) -> Option<OsString>) -> Vec<PathBuf> {
    let server = var("PULSE_SERVER").and_then(|s| {
        let s = s.into_string().ok()?;
        let path = s.strip_prefix("unix:").unwrap_or(&s);
        path.starts_with('/').then(|| PathBuf::from(path))
    });
    let under = |name, file| var(name).map(|dir| PathBuf::from(dir).join(file));
    let runtime = under("PULSE_RUNTIME_PATH", "native");
    let session = under("XDG_RUNTIME_DIR", "pulse/native");
    [server, runtime, session].into_iter().flatten().collect()
}

/// PipeWire checks only the length. Nothing but libpulse writes the file.
fn cookie(file: Option<Vec<u8>>) -> Vec<u8> {
    file.and_then(|c| c.get(..COOKIE_LENGTH).map(<[u8]>::to_vec))
        .unwrap_or_else(|| vec![0; COOKIE_LENGTH])
}

/// The one connection of a backend. The client waits for the server without an end and
/// may leave its thread behind when dropped; shutting the socket ends both.
pub(super) struct Line {
    sockets: Vec<PathBuf>,
    state: Mutex<LineState>,
}

#[derive(Default)]
struct LineState {
    quit: bool,
    in_use: bool,
    socket: Option<UnixStream>,
}

impl Line {
    pub(super) fn new() -> Line {
        Line::to(socket_paths(|name| std::env::var_os(name)))
    }

    fn to(sockets: Vec<PathBuf>) -> Line {
        Line {
            sockets,
            state: Mutex::default(),
        }
    }

    /// `None` without a sound server.
    pub(super) fn begin(&self) -> Option<Client> {
        {
            let mut state = lock(&self.state);
            if state.quit {
                return None;
            }
            state.in_use = true;
        }
        self.connect()
    }

    fn connect(&self) -> Option<Client> {
        let (socket, cookie) = self.dial()?;
        let client = Client::new_unix(APP_NAME, socket, Some(cookie)).ok();
        if client.is_none() {
            self.disconnect();
        }
        client
    }

    /// A new connection, and what the server wants to see first.
    fn dial(&self) -> Option<(UnixStream, Vec<u8>)> {
        let socket = self.sockets.iter().find_map(|path| self.reach(path))?;
        {
            let mut state = lock(&self.state);
            if !state.in_use {
                return None;
            }
            state.socket = Some(socket.try_clone().ok()?);
        }
        let file = cookie_path_from_env().and_then(|p| std::fs::read(p).ok());
        Some((socket, cookie(file)))
    }

    /// The blocking connect cannot be ended while the queue of a hung server is full.
    fn reach(&self, path: &Path) -> Option<UnixStream> {
        loop {
            match mio::net::UnixStream::connect(path) {
                Ok(socket) => {
                    let socket = UnixStream::from(socket);
                    return socket.set_nonblocking(false).is_ok().then_some(socket);
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock && self.in_use() => {
                    thread::sleep(SHORT_WAIT);
                }
                Err(_) => return None,
            }
        }
    }

    pub(super) fn in_use(&self) -> bool {
        lock(&self.state).in_use
    }

    fn disconnect(&self) {
        if let Some(socket) = lock(&self.state).socket.take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    pub(super) fn hang_up(&self) {
        lock(&self.state).in_use = false;
        self.disconnect();
    }

    /// Hangs up for good.
    pub(super) fn quit(&self) {
        {
            let mut state = lock(&self.state);
            state.quit = true;
            state.in_use = false;
        }
        self.disconnect();
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// A connection that is told when the default sink may have changed. The client of the crate
/// cannot subscribe to that.
struct Subscription {
    socket: BufReader<UnixStream>,
    version: u16,
    seq: u32,
    /// An event came that `wait` has not returned for.
    news: bool,
}

impl Subscription {
    fn new(socket: UnixStream, cookie: Vec<u8>) -> Result<Subscription, ProtocolError> {
        let mut s = Subscription {
            socket: BufReader::new(socket),
            version: MAX_VERSION,
            seq: 0,
            news: false,
        };
        let auth: AuthReply = s.ask(Command::Auth(AuthParams {
            version: MAX_VERSION,
            supports_shm: false,
            supports_memfd: false,
            cookie,
        }))?;
        s.version = MAX_VERSION.min(auth.version);
        let mut props = Props::new();
        props.set(Prop::ApplicationName, APP_NAME);
        let _: SetClientNameReply = s.ask(Command::SetClientName(props))?;
        // Also the sinks: the default can be named before its sink is there.
        let events = SubscriptionMask::SERVER | SubscriptionMask::SINK;
        s.request(&Command::Subscribe(events))?;
        Ok(s)
    }

    /// The next message, and what comes after its tag.
    fn read(&mut self) -> Result<(u32, Command, Vec<u8>), ProtocolError> {
        let length = protocol::read_descriptor(&mut self.socket)?.length;
        let mut message = vec![0; length as usize];
        self.socket.read_exact(&mut message)?;
        let mut rest = &message[..];
        let (seq, command) = Command::read_tag_prefixed(&mut rest, self.version)?;
        Ok((seq, command, rest.to_vec()))
    }

    fn request(&mut self, command: &Command) -> Result<Vec<u8>, ProtocolError> {
        self.seq += 1;
        protocol::write_command_message(self.socket.get_mut(), self.seq, command, self.version)?;
        loop {
            match self.read()? {
                (_, Command::SubscribeEvent(_), _) => self.news = true,
                (seq, Command::Reply, rest) if seq == self.seq => return Ok(rest),
                (seq, Command::Error(e), _) if seq == self.seq => {
                    return Err(ProtocolError::ServerError(e));
                }
                _ => {}
            }
        }
    }

    fn ask<R: CommandReply>(&mut self, command: Command) -> Result<R, ProtocolError> {
        let reply = self.request(&command)?;
        TagStructReader::new(&mut &reply[..], self.version).read()
    }

    fn default_sink(&mut self) -> Result<Option<u32>, ProtocolError> {
        let default = GetSinkInfo {
            index: None,
            name: Some(DEFAULT_SINK.to_owned()),
        };
        match self.ask::<SinkInfo>(Command::GetSinkInfo(default)) {
            Ok(sink) => Ok((!is_dummy(&sink)).then_some(sink.index)),
            Err(ProtocolError::ServerError(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Returns after the next event.
    fn wait(&mut self) -> Result<(), ProtocolError> {
        while !std::mem::take(&mut self.news) {
            self.news = matches!(self.read()?.1, Command::SubscribeEvent(_));
        }
        Ok(())
    }
}

/// Reports a default sink other than `tried`, until the line is hung up or the server is gone.
fn listen(line: &Line, tried: Option<u32>, lost: &Lost) {
    let mut seen = Seen(tried);
    loop {
        line.disconnect();
        let subscribed = line.dial().map(|(s, cookie)| Subscription::new(s, cookie));
        let Some(Ok(mut server)) = subscribed else {
            return;
        };
        let mut answered = false;
        while let Ok(now) = server.default_sink() {
            answered = true;
            if seen.moves_to(now) {
                lost.moved();
            }
            if server.wait().is_err() {
                break;
            }
        }
        // One that was restarted is there again.
        if !answered {
            return;
        }
        // Its sinks have new numbers.
        seen = Seen(None);
    }
}

/// Left behind by an open that failed on the default sink.
struct Listener {
    line: Arc<Line>,
    thread: Option<JoinHandle<()>>,
}

impl Listener {
    fn new(line: Arc<Line>, tried: Option<u32>, lost: Arc<Lost>) -> Listener {
        let on = line.clone();
        Listener {
            line,
            thread: Some(thread::spawn(move || listen(&on, tried, &lost))),
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.line.hang_up();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn name_of(sink: &SinkInfo) -> String {
    let name = sink.description.as_ref().unwrap_or(&sink.name);
    name.to_string_lossy().into_owned()
}

fn is_dummy(sink: &SinkInfo) -> bool {
    sink.name.as_c_str() == DUMMY_SINK
}

fn default_sink(client: &Client) -> Option<SinkInfo> {
    block_on(client.sink_info_by_name(DEFAULT_SINK.to_owned())).ok()
}

pub(super) fn list_devices() -> Vec<DeviceInfo> {
    let line = Line::new();
    let Some(client) = line.begin() else {
        return Vec::new();
    };
    let default = default_sink(&client).map(|s| s.index);
    let sinks = block_on(client.list_sinks()).unwrap_or_default();
    sinks
        .iter()
        .map(|sink| DeviceInfo {
            name: name_of(sink),
            is_default: default == Some(sink.index),
            current: None,
            formats: Vec::new(),
        })
        .collect()
}

/// In the order FFmpeg gives the channels. The server mixes stereo to any other sink.
fn channel_map(sink_channels: u8) -> ChannelMap {
    use ChannelPosition::*;
    let surround = [
        FrontLeft,
        FrontRight,
        FrontCenter,
        Lfe,
        RearLeft,
        RearRight,
        SideLeft,
        SideRight,
    ];
    match sink_channels {
        1 => ChannelMap::mono(),
        n @ (6 | 8) => ChannelMap::new(surround.into_iter().take(n as usize)),
        _ => ChannelMap::stereo(),
    }
}

/// When a byte of the stream is heard, from what the server last said.
struct Timeline {
    bytes_per_sec: f64,
    written: AtomicU64,
    polls: Mutex<Polls>,
}

#[derive(Default)]
struct Polls {
    /// When the first byte would have been heard, had playback never stopped. The server
    /// updates its position once a cycle and does not say how old it is, so each is too
    /// late by up to a cycle and the earliest is the best.
    starts: VecDeque<Instant>,
    playing_for: u64,
    outdated: bool,
}

impl Timeline {
    fn new(format: AudioFormat) -> Timeline {
        Timeline {
            bytes_per_sec: f64::from(format.sample_rate)
                * f64::from(format.channels)
                * SAMPLE_BYTES as f64,
            written: AtomicU64::new(0),
            polls: Mutex::default(),
        }
    }

    /// `t` is what the server said at `at`.
    fn update(&self, at: Instant, t: &PlaybackLatency) {
        // Before the first cycle the position and the delay of the sink are both zero.
        if !t.playing {
            return;
        }
        let played = Duration::from_secs_f64(t.read_offset.max(0) as f64 / self.bytes_per_sec);
        let start = (at + Duration::from_micros(t.sink_usec)).checked_sub(played);
        let mut polls = lock(&self.polls);
        // It counts from zero again after an underrun.
        if polls.outdated || t.playing_for < polls.playing_for {
            polls.starts.clear();
        }
        polls.outdated = false;
        polls.playing_for = t.playing_for;
        if polls.starts.len() == TIMING_POLLS {
            polls.starts.pop_front();
        }
        polls.starts.extend(start);
    }

    /// The next poll replaces all earlier ones.
    fn outdate(&self) {
        lock(&self.polls).outdated = true;
    }

    fn start(&self) -> Option<Instant> {
        lock(&self.polls).starts.iter().min().copied()
    }

    /// Counts `len` more bytes and returns how long after `now` the first of them is heard.
    fn write(&self, now: Instant, len: usize) -> Duration {
        let before = self.written.fetch_add(len as u64, Ordering::Relaxed);
        let queued = Duration::from_secs_f64(before as f64 / self.bytes_per_sec);
        // Until the server plays, the bytes before these are all still to be heard.
        self.start()
            .map_or(queued, |s| (s + queued).saturating_duration_since(now))
    }
}

/// Kept by whichever stream plays it, until the output is closed.
struct Playback {
    renderer: Renderer,
    samples: Vec<f32>,
}

impl Playback {
    fn render(&mut self, out: &mut [u8], latency: Duration) {
        self.samples.resize(out.len() / SAMPLE_BYTES, 0.0);
        self.renderer.fill_report(&mut self.samples, latency);
        let (bytes, _) = out.as_chunks_mut::<SAMPLE_BYTES>();
        for (b, s) in bytes.iter_mut().zip(&self.samples) {
            *b = s.to_le_bytes();
        }
    }
}

struct Output {
    line: Arc<Line>,
    device: Option<String>,
    format: AudioFormat,
    channel_map: ChannelMap,
    playback: Arc<Mutex<Option<Playback>>>,
}

impl Output {
    fn start(&self, client: &Client, sink: &SinkInfo) -> Result<Stream, ClientError> {
        let period = self.format.sample_rate / PERIODS_PER_SEC
            * u32::from(self.format.channels)
            * SAMPLE_BYTES as u32;
        let mut props = Props::new();
        props.set(Prop::ApplicationId, APP_ID);
        props.set(Prop::ApplicationIconName, APP_ID);
        let params = PlaybackStreamParams {
            sample_spec: SampleSpec {
                format: SampleFormat::Float32Le,
                channels: self.channel_map.num_channels(),
                sample_rate: self.format.sample_rate,
            },
            channel_map: self.channel_map,
            // Without one the stream follows the system default.
            sink_index: self.device.as_ref().map(|_| sink.index),
            buffer_attr: BufferAttr {
                target_length: 2 * period,
                minimum_request_length: period,
                ..BufferAttr::default()
            },
            flags: StreamFlags {
                adjust_latency: true,
                ..StreamFlags::default()
            },
            props,
            ..PlaybackStreamParams::default()
        };
        let timeline = Arc::new(Timeline::new(self.format));
        let written = timeline.clone();
        let playback = self.playback.clone();
        let render = move |out: &mut [u8]| {
            let latency = written.write(Instant::now(), out.len());
            match lock(&playback).as_mut() {
                Some(playback) => playback.render(out, latency),
                None => out.fill(0),
            }
            out.len()
        };
        let stream = block_on(client.create_playback_stream(params, render.as_playback_source()))?;
        Ok(Stream {
            client: client.clone(),
            chosen: self.device.is_some(),
            sink: sink.index,
            stream,
            timeline,
        })
    }

    fn restart(&self) -> Option<Stream> {
        let client = self.line.connect()?;
        let sink = find_sink(&client, self.device.as_deref()).ok()?;
        self.start(&client, &sink).ok()
    }

    fn watch(self, mut stream: Stream, stopped: mpsc::Receiver<()>, lost: Arc<Lost>) {
        self.play(&mut stream, stopped);
        self.line.disconnect();
        if !self.line.in_use() {
            return;
        }
        lost.fire();
        if self.device.is_none() {
            let sink = stream.sink;
            drop(stream);
            listen(&self.line, Some(sink), &lost);
        }
    }

    /// Returns when the output is closed or lost. Asks the server for its position; its
    /// answer is also the only sign that the stream was ended there, because the client
    /// ignores that message.
    fn play(&self, stream: &mut Stream, stopped: mpsc::Receiver<()>) {
        let mut answered = false;
        loop {
            match stream.ask() {
                Ok(()) => answered = true,
                // The client also gives up when its wait is interrupted, as it is when
                // the session is frozen for a suspend. The server is still there then.
                Err(ClientError::Disconnected | ClientError::Io(_)) if answered => {
                    answered = false;
                    match self.restart() {
                        Some(again) => *stream = again,
                        None => return,
                    }
                }
                Err(_) => return,
            }
            let wait = match stream.timeline.start() {
                Some(_) => TIMING_INTERVAL,
                None => SHORT_WAIT,
            };
            if stopped.recv_timeout(wait) != Err(mpsc::RecvTimeoutError::Timeout) {
                return;
            }
        }
    }
}

struct Stream {
    client: Client,
    /// By name, rather than the system default.
    chosen: bool,
    sink: u32,
    stream: PlaybackStream,
    timeline: Arc<Timeline>,
}

impl Stream {
    fn ask(&mut self) -> Result<(), ClientError> {
        let asked = Instant::now();
        let t = block_on(self.stream.timing_info())?;
        self.timeline.update(asked + asked.elapsed() / 2, &t);
        if self.chosen {
            // The server moves the stream to the default device when this one disappears.
            block_on(self.client.sink_info(self.sink))?;
        } else if let Some(sink) = default_sink(&self.client)
            && sink.index != self.sink
        {
            // The server moved the stream there: there is no output left.
            if is_dummy(&sink) {
                return Err(ClientError::ServerError(PulseError::NoEntity));
            }
            self.sink = sink.index;
            self.timeline.outdate();
        }
        Ok(())
    }
}

struct Playing {
    line: Arc<Line>,
    playback: Arc<Mutex<Option<Playback>>>,
    stop: Option<mpsc::Sender<()>>,
    watch: Option<JoinHandle<()>>,
}

impl Drop for Playing {
    fn drop(&mut self) {
        // The client may ask for sound once more before it sees that the socket is shut.
        lock(&self.playback).take();
        self.stop.take();
        self.line.hang_up();
        if let Some(t) = self.watch.take() {
            let _ = t.join();
        }
    }
}

fn find_sink(client: &Client, name: Option<&str>) -> Result<SinkInfo, MessageKey> {
    let default = default_sink(client).filter(|s| !is_dummy(s));
    resolve_device(name, default, |name| {
        let sinks = block_on(client.list_sinks()).ok()?;
        sinks.into_iter().find(|s| name_of(s) == name)
    })
}

pub(super) fn open(
    line: &Arc<Line>,
    client: Client,
    name: Option<&str>,
    feed: AudioFeed,
    shared: Arc<Shared>,
) -> Result<(Box<dyn Any>, OpenedAudio), Failed> {
    let lost = feed.lost.clone();
    let sink = find_sink(&client, name);
    let tried = sink.as_ref().ok().map(|s| s.index);
    let opened = sink.and_then(|sink| open_on(&sink, line, &client, name, feed, shared));
    opened.map_err(|key| {
        if name.is_some() {
            line.hang_up();
            return key.into();
        }
        let listener = Listener::new(line.clone(), tried, lost);
        Failed {
            key,
            listener: Some(Box::new(listener)),
        }
    })
}

fn open_on(
    sink: &SinkInfo,
    line: &Arc<Line>,
    client: &Client,
    name: Option<&str>,
    feed: AudioFeed,
    shared: Arc<Shared>,
) -> Result<(Box<dyn Any>, OpenedAudio), MessageKey> {
    let channel_map = channel_map(sink.channel_map.num_channels());
    let format = AudioFormat {
        sample_rate: sink.sample_spec.sample_rate,
        channels: channel_map.num_channels().into(),
    };
    let lost = feed.lost.clone();
    let playback = Arc::new(Mutex::new(Some(Playback {
        renderer: Renderer::new(feed, shared, format),
        samples: Vec::new(),
    })));
    let output = Output {
        line: line.clone(),
        device: name.map(str::to_string),
        format,
        channel_map,
        playback: playback.clone(),
    };
    let stream = output
        .start(client, sink)
        .map_err(|_| MessageKey::AudioOpenFailed)?;
    let (stop, stopped) = mpsc::channel();
    let playing = Playing {
        line: line.clone(),
        playback,
        stop: Some(stop),
        watch: Some(thread::spawn(move || output.watch(stream, stopped, lost))),
    };
    Ok((
        Box::new(playing),
        OpenedAudio::shared(format, BitDepth::F32),
    ))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use pulseaudio::protocol::{
        CreatePlaybackStreamReply, FormatInfo, SubscriptionEvent, SubscriptionEventFacility,
        SubscriptionEventType,
    };

    use super::*;
    use crate::audio::{AudioBackend, AudioSettings, CpalBackend, CpalMixer};
    use crate::clock::PlaybackClock;

    /// What the server says about its sink and the stream.
    #[derive(Clone, Copy)]
    struct Position {
        sink: u32,
        sink_ms: u64,
        playing: bool,
        playing_for: u64,
        read: i64,
    }

    impl Position {
        const START: Position = Position {
            sink: 7,
            sink_ms: 0,
            playing: false,
            playing_for: 0,
            read: 0,
        };

        fn latency(self) -> PlaybackLatency {
            let now = std::time::SystemTime::now();
            PlaybackLatency {
                sink_usec: self.sink_ms * 1000,
                source_usec: 0,
                playing: self.playing,
                local_time: now,
                remote_time: now,
                write_offset: 0,
                read_offset: self.read,
                underrun_for: 0,
                playing_for: self.playing_for,
            }
        }
    }

    /// Answers so many requests of each connection and then hangs without closing it.
    struct FakeServer {
        path: PathBuf,
        open: Arc<AtomicUsize>,
        sink_gone: Arc<AtomicBool>,
        /// The sink is the one the server stands in with when it has no output.
        dummy: Arc<AtomicBool>,
        position: Arc<Mutex<Position>>,
        /// Connections that asked to be told of changes.
        subscribed: Arc<Mutex<Vec<UnixStream>>>,
        /// How often they were told what the default sink is.
        told: Arc<AtomicUsize>,
        _dir: tempfile::TempDir,
    }

    impl FakeServer {
        fn new(answers: usize) -> FakeServer {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("native");
            let listener = UnixListener::bind(&path).unwrap();
            let open = Arc::new(AtomicUsize::new(0));
            let sink_gone = Arc::new(AtomicBool::new(false));
            let dummy = Arc::new(AtomicBool::new(false));
            let position = Arc::new(Mutex::new(Position::START));
            let (count, gone, at) = (open.clone(), sink_gone.clone(), position.clone());
            let stands_in = dummy.clone();
            let subscribed = Arc::new(Mutex::new(Vec::new()));
            let told = Arc::new(AtomicUsize::new(0));
            let (listeners, answered) = (subscribed.clone(), told.clone());
            thread::spawn(move || {
                for socket in listener.incoming() {
                    let (count, gone, at) = (count.clone(), gone.clone(), at.clone());
                    let (dummy, listeners) = (stands_in.clone(), listeners.clone());
                    let told = answered.clone();
                    count.fetch_add(1, Ordering::SeqCst);
                    thread::spawn(move || {
                        serve(
                            socket.unwrap(),
                            answers,
                            &gone,
                            &dummy,
                            &at,
                            &listeners,
                            &told,
                        );
                        count.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
            FakeServer {
                path,
                open,
                sink_gone,
                dummy,
                position,
                subscribed,
                told,
                _dir: dir,
            }
        }

        /// The default is another sink: the stand-in, or a real one.
        fn switch(&self, sink: u32, dummy: bool) {
            lock(&self.position).sink = sink;
            self.dummy.store(dummy, Ordering::SeqCst);
            self.tell();
        }

        /// Something changed, as every server says without details.
        fn tell(&self) {
            let event = Command::SubscribeEvent(SubscriptionEvent {
                event_facility: SubscriptionEventFacility::Server,
                event_type: SubscriptionEventType::Changed,
                index: None,
            });
            for mut socket in lock(&self.subscribed).iter() {
                let _ = protocol::write_command_message(&mut socket, u32::MAX, &event, MAX_VERSION);
            }
        }

        /// Listeners have been told the default sink so many times.
        fn has_told(&self, times: usize) -> bool {
            eventually(|| self.told.load(Ordering::SeqCst) == times)
        }

        /// As a restart does.
        fn drop_listeners(&self) {
            for socket in lock(&self.subscribed).drain(..) {
                let _ = socket.shutdown(Shutdown::Both);
            }
        }

        fn line(&self) -> Line {
            Line::to(vec![self.path.clone()])
        }

        fn backend(&self) -> CpalBackend {
            let line = Arc::new(self.line());
            CpalBackend::with(Arc::new(CpalMixer { line }), None)
        }

        /// A stream to the default sink that is asked by hand, and its connection.
        fn stream(&self) -> (Stream, Arc<Line>) {
            let line = Arc::new(self.line());
            let client = line.begin().unwrap();
            let sink = default_sink(&client).unwrap();
            let output = Output {
                line: line.clone(),
                device: None,
                format: MONO,
                channel_map: ChannelMap::mono(),
                playback: Arc::default(),
            };
            (output.start(&client, &sink).unwrap(), line)
        }

        /// Asks once more, and returns how many ms after `since` the first byte is heard.
        fn ask(&self, s: &mut Stream, since: Instant, p: Position) -> Option<u128> {
            *lock(&self.position) = p;
            s.ask().unwrap();
            let start = s.timeline.start()?;
            Some(start.duration_since(since).as_millis())
        }

        /// The client has let go of every connection.
        fn left(&self) -> bool {
            eventually(|| self.open.load(Ordering::SeqCst) == 0)
        }
    }

    const MONO: AudioFormat = AudioFormat {
        sample_rate: 48_000,
        channels: 1,
    };
    const SECOND: i64 = 48_000 * SAMPLE_BYTES as i64;

    fn serve(
        socket: UnixStream,
        answers: usize,
        sink_gone: &AtomicBool,
        dummy: &AtomicBool,
        position: &Mutex<Position>,
        subscribed: &Mutex<Vec<UnixStream>>,
        told: &AtomicUsize,
    ) {
        let mut out = socket.try_clone().unwrap();
        let mut input = BufReader::new(socket);
        let mut asked = 0;
        let mut listens = false;
        while let Ok(message) = protocol::read_descriptor(&mut input) {
            let mut payload = (&mut input).take(message.length.into());
            if message.channel != u32::MAX {
                let _ = io::copy(&mut payload, &mut io::sink());
                continue;
            }
            let (seq, command) = Command::read_tag_prefixed(&mut payload, MAX_VERSION).unwrap();
            asked += 1;
            if asked > answers {
                continue;
            }
            let position = *lock(position);
            let mut sink = SinkInfo::new_dummy(position.sink);
            if dummy.load(Ordering::SeqCst) {
                sink.name = DUMMY_SINK.to_owned();
            }
            let counts = listens && matches!(command, Command::GetSinkInfo(_));
            let _ = match command {
                Command::GetSinkInfo(_) if sink_gone.load(Ordering::SeqCst) => {
                    protocol::write_error(&mut out, seq, &PulseError::NoEntity)
                }
                Command::Auth(_) => reply(
                    &mut out,
                    seq,
                    &AuthReply {
                        version: MAX_VERSION,
                        use_memfd: false,
                        use_shm: false,
                    },
                ),
                Command::SetClientName(_) => {
                    reply(&mut out, seq, &SetClientNameReply { client_id: 1 })
                }
                Command::GetSinkInfo(_) => reply(&mut out, seq, &sink),
                Command::GetSinkInfoList => reply(&mut out, seq, &vec![sink]),
                Command::CreatePlaybackStream(p) => reply(
                    &mut out,
                    seq,
                    &CreatePlaybackStreamReply {
                        channel: 0,
                        stream_index: 1,
                        requested_bytes: 4096,
                        buffer_attr: p.buffer_attr,
                        sample_spec: p.sample_spec,
                        channel_map: p.channel_map,
                        stream_latency: 0,
                        sink_index: sink.index,
                        sink_name: Some(sink.name),
                        suspended: false,
                        format: FormatInfo::default(),
                    },
                ),
                Command::Subscribe(_) => {
                    listens = true;
                    lock(subscribed).push(out.try_clone().unwrap());
                    protocol::write_ack_message(&mut out, seq)
                }
                Command::GetPlaybackLatency(_) => reply(&mut out, seq, &position.latency()),
                _ => protocol::write_ack_message(&mut out, seq),
            };
            if counts {
                told.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    fn reply<R: CommandReply>(
        out: &mut UnixStream,
        seq: u32,
        reply: &R,
    ) -> Result<(), protocol::ProtocolError> {
        protocol::write_reply_message(out, seq, reply, MAX_VERSION)
    }

    fn eventually(what: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if what() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn feed() -> (AudioFeed, Arc<AtomicUsize>) {
        let lost = Arc::new(AtomicUsize::new(0));
        let count = lost.clone();
        let on_lost = Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        });
        (AudioFeed::new(PlaybackClock::new(), 4, on_lost).1, lost)
    }

    fn named(sink: &SinkInfo) -> AudioSettings {
        AudioSettings {
            device: Some(name_of(sink)),
            ..AudioSettings::default()
        }
    }

    #[test]
    fn a_server_that_hangs_holds_up_neither_close_nor_quitting() {
        let settings = named(&SinkInfo::new_dummy(7));
        for answers in 0..12 {
            let server = FakeServer::new(answers);
            let mut backend = server.backend();
            let quit = backend.interrupter();
            let (feed, lost) = feed();
            let settings = settings.clone();
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let opened = backend.open(&settings, feed).is_ok();
                tx.send(opened).unwrap();
                thread::sleep(Duration::from_millis(250));
                backend.close();
                tx.send(true).unwrap();
            });
            let wait = Duration::from_secs(5);
            // Two for the handshake, two to find the sink, one to start the stream.
            if answers < 5 {
                assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
                quit();
                assert_eq!(rx.recv_timeout(wait), Ok(false), "{answers}");
            } else {
                assert_eq!(rx.recv_timeout(wait), Ok(true), "{answers}");
            }
            assert_eq!(rx.recv_timeout(wait), Ok(true), "{answers}");
            assert!(server.left(), "{answers}");
            assert_eq!(lost.load(Ordering::SeqCst), 0, "{answers}");
        }
    }

    #[test]
    fn after_quitting_nothing_opens() {
        let server = FakeServer::new(usize::MAX);
        let mut backend = server.backend();
        backend.interrupter()();
        let opened = backend.open(&AudioSettings::default(), feed().0);
        assert_eq!(opened, Err(MessageKey::AudioOpenFailed));
        assert_eq!(server.open.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn only_a_chosen_sink_that_disappears_is_a_loss() {
        for (settings, want) in [
            (named(&SinkInfo::new_dummy(7)), 1),
            (AudioSettings::default(), 0),
        ] {
            let server = FakeServer::new(usize::MAX);
            let mut backend = server.backend();
            let (feed, lost) = feed();
            backend.open(&settings, feed).unwrap();
            thread::sleep(Duration::from_millis(250));
            assert_eq!(lost.load(Ordering::SeqCst), 0);
            server.sink_gone.store(true, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(500));
            assert_eq!(lost.load(Ordering::SeqCst), want);
        }
    }

    #[test]
    fn a_default_that_becomes_the_dummy_sink_is_a_loss() {
        for (settings, want) in [
            (AudioSettings::default(), 1),
            (named(&SinkInfo::new_dummy(7)), 0),
        ] {
            let server = FakeServer::new(usize::MAX);
            let mut backend = server.backend();
            let (feed, lost) = feed();
            backend.open(&settings, feed).unwrap();
            thread::sleep(Duration::from_millis(250));
            server.dummy.store(true, Ordering::SeqCst);
            lock(&server.position).sink = 8;
            thread::sleep(Duration::from_millis(500));
            assert_eq!(lost.load(Ordering::SeqCst), want);
        }
    }

    #[test]
    fn the_dummy_sink_is_no_default_output() {
        let server = FakeServer::new(usize::MAX);
        server.dummy.store(true, Ordering::SeqCst);
        let mut backend = server.backend();
        let opened = backend.open(&AudioSettings::default(), feed().0);
        assert_eq!(opened, Err(MessageKey::AudioNoDevice));
        // Asked for by name it plays.
        let mut sink = SinkInfo::new_dummy(7);
        sink.name = DUMMY_SINK.to_owned();
        let chosen = named(&sink);
        assert!(backend.open(&chosen, feed().0).is_ok());
    }

    fn moves() -> (AudioFeed, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (mut feed, lost) = feed();
        let moved = Arc::new(AtomicUsize::new(0));
        let count = moved.clone();
        feed.on_default_moved(Box::new(move |_| {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        (feed, lost, moved)
    }

    #[test]
    fn a_failed_open_tells_when_there_is_a_default_again() {
        let server = FakeServer::new(usize::MAX);
        server.dummy.store(true, Ordering::SeqCst);
        let mut backend = server.backend();
        let (feed, lost, moved) = moves();
        let count = || moved.load(Ordering::SeqCst);
        assert!(backend.open(&AudioSettings::default(), feed).is_err());
        assert!(server.has_told(1));
        // Told of something else.
        server.tell();
        assert!(server.has_told(2));
        assert_eq!(count(), 0);
        server.switch(7, false);
        assert!(eventually(|| count() == 1));
        // The same sink again, and then again after there was none.
        server.tell();
        assert!(server.has_told(4));
        assert_eq!(count(), 1);
        server.switch(9, true);
        assert!(server.has_told(5));
        server.switch(7, false);
        assert!(eventually(|| count() == 2));
        assert_eq!(lost.load(Ordering::SeqCst), 0);

        backend.close();
        assert!(server.left());
        server.switch(8, false);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(count(), 2);
    }

    #[test]
    fn a_default_that_changed_before_anybody_listened_is_told() {
        let server = FakeServer::new(usize::MAX);
        let line = Arc::new(server.line());
        assert!(line.begin().is_some());
        let (feed, _, moved) = moves();
        let listener = Listener::new(line, Some(6), feed.lost.clone());
        assert!(eventually(|| moved.load(Ordering::SeqCst) == 1));
        drop(listener);
        assert!(server.left());
    }

    #[test]
    fn a_listener_goes_on_after_the_server_was_restarted() {
        let server = FakeServer::new(usize::MAX);
        server.dummy.store(true, Ordering::SeqCst);
        let mut backend = server.backend();
        let (feed, _, moved) = moves();
        assert!(backend.open(&AudioSettings::default(), feed).is_err());
        assert!(server.has_told(1));
        server.drop_listeners();
        assert!(server.has_told(2));
        server.switch(7, false);
        assert!(eventually(|| moved.load(Ordering::SeqCst) == 1));
    }

    /// Another sink can have the number then.
    #[test]
    fn after_a_restart_any_default_is_news() {
        let server = FakeServer::new(usize::MAX);
        let line = Arc::new(server.line());
        assert!(line.begin().is_some());
        let (feed, _, moved) = moves();
        let _listener = Listener::new(line, Some(7), feed.lost.clone());
        assert!(server.has_told(1));
        assert_eq!(moved.load(Ordering::SeqCst), 0);
        server.drop_listeners();
        assert!(eventually(|| moved.load(Ordering::SeqCst) == 1));
    }

    #[test]
    fn a_chosen_sink_that_does_not_open_leaves_no_listener() {
        let server = FakeServer::new(usize::MAX);
        let mut backend = server.backend();
        let settings = AudioSettings {
            device: Some("not there".into()),
            ..AudioSettings::default()
        };
        assert!(backend.open(&settings, feed().0).is_err());
        assert!(server.left());
        assert!(lock(&server.subscribed).is_empty());
    }

    #[test]
    fn a_lost_default_tells_when_there_is_one_again() {
        let server = FakeServer::new(usize::MAX);
        let mut backend = server.backend();
        let (feed, lost, moved) = moves();
        backend.open(&AudioSettings::default(), feed).unwrap();
        server.switch(8, true);
        assert!(eventually(|| lost.load(Ordering::SeqCst) == 1));
        assert!(server.has_told(1));
        server.switch(7, false);
        assert!(eventually(|| moved.load(Ordering::SeqCst) == 1));
        backend.close();
        assert!(server.left());
    }

    #[test]
    fn a_listener_on_a_server_that_hangs_holds_up_neither_close_nor_quitting() {
        // Two for the handshake, one to find that there is only the stand-in.
        for (answers, quits) in (3..7).flat_map(|n| [(n, false), (n, true)]) {
            let server = FakeServer::new(answers);
            server.dummy.store(true, Ordering::SeqCst);
            let mut backend = server.backend();
            let quit = backend.interrupter();
            let (tx, rx) = mpsc::channel();
            assert!(backend.open(&AudioSettings::default(), feed().0).is_err());
            thread::sleep(Duration::from_millis(100));
            thread::spawn(move || {
                if quits {
                    quit();
                }
                backend.close();
                tx.send(()).unwrap();
            });
            let closed = rx.recv_timeout(Duration::from_secs(5));
            assert_eq!(closed, Ok(()), "{answers} {quits}");
            assert!(server.left(), "{answers} {quits}");
        }
    }

    /// Counts the threads of the process, so it runs in one of its own.
    #[test]
    fn a_client_that_played_nothing_leaves_no_thread_behind() {
        const ALONE: &str = "SHARPCUT_TEST_ALONE";
        if std::env::var_os(ALONE).is_none() {
            let name = thread::current().name().unwrap().to_string();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(ALONE, "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            return;
        }
        let threads = || std::fs::read_dir("/proc/self/task").unwrap().count();
        let server = FakeServer::new(usize::MAX);
        let before = threads();
        for _ in 0..20 {
            let line = server.line();
            let client = line.begin().unwrap();
            assert!(default_sink(&client).is_some());
            // Only a client that is asleep again misses that nobody needs it.
            thread::sleep(Duration::from_millis(60));
        }
        assert!(eventually(|| threads() <= before), "{}", threads() - before);
    }

    #[test]
    fn the_cookie_has_the_length_the_server_wants() {
        let blank = vec![0; COOKIE_LENGTH];
        for file in [None, Some(vec![]), Some(vec![1; 10])] {
            assert_eq!(cookie(file), blank);
        }
        for len in [COOKIE_LENGTH, COOKIE_LENGTH + 1] {
            assert_eq!(cookie(Some(vec![1; len])), vec![1; COOKIE_LENGTH]);
        }
    }

    #[test]
    fn the_server_is_looked_for_where_libpulse_does() {
        let paths = |server: &'static str| {
            socket_paths(|name| {
                let value = match name {
                    "PULSE_SERVER" => server,
                    "PULSE_RUNTIME_PATH" => "/pulse",
                    "XDG_RUNTIME_DIR" => "/run",
                    _ => return None,
                };
                Some(value.into())
            })
        };
        let rest = ["/pulse/native", "/run/pulse/native"].map(PathBuf::from);
        for server in ["unix:/a/b", "/a/b"] {
            let got = paths(server);
            assert_eq!(got[0], PathBuf::from("/a/b"));
            assert_eq!(got[1..], rest);
        }
        assert_eq!(paths("tcp:somewhere"), rest);
        assert_eq!(paths(""), rest);
    }

    #[test]
    fn a_socket_nobody_listens_on_is_passed_over() {
        let server = FakeServer::new(usize::MAX);
        let dead = server.path.with_file_name("dead");
        drop(UnixListener::bind(&dead).unwrap());
        let missing = server.path.with_file_name("missing");
        let line = Line::to(vec![missing, dead, server.path.clone()]);
        assert!(line.begin().is_some());
    }

    #[test]
    fn a_position_up_to_a_cycle_old_does_not_delay_the_sound() {
        let t = Timeline::new(MONO);
        let start = Instant::now();
        // The position moves every 170 ms and is asked for every 100 ms.
        let poll = |ms: u64, late: u64| {
            let at = ms.saturating_sub(late) / 170 * 170;
            let read = SECOND * at as i64 / 1000;
            t.update(start + Duration::from_millis(ms), &heard(read, 0));
        };
        let start_of = || t.start().unwrap().duration_since(start);
        for i in 0..20 {
            poll(i * 100, 0);
        }
        assert!(start_of() <= Duration::from_millis(20), "{:?}", start_of());
        // A delay of half a second that the server does not report as an underrun.
        for i in 20..40 {
            poll(i * 100, 500);
        }
        assert!(start_of() >= Duration::from_millis(500), "{:?}", start_of());
        assert!(start_of() <= Duration::from_millis(520), "{:?}", start_of());
    }

    fn heard(read: i64, sink_ms: u64) -> PlaybackLatency {
        let playing = true;
        Position {
            read,
            sink_ms,
            playing,
            ..Position::START
        }
        .latency()
    }

    #[test]
    fn what_is_written_is_heard_after_all_that_is_queued_and_the_sink() {
        let t = Timeline::new(MONO);
        let start = Instant::now();
        assert_eq!(t.write(start, SECOND as usize), Duration::ZERO);
        t.update(start, &heard(0, 30));
        let write = |at| t.write(at, SECOND as usize);
        assert_eq!(write(start), Duration::from_millis(1030));
        let later = start + Duration::from_millis(500);
        t.update(later, &heard(SECOND / 2, 30));
        assert_eq!(write(later), Duration::from_millis(1530));
    }

    #[test]
    fn a_late_write_is_heard_at_once() {
        let t = Timeline::new(MONO);
        let start = Instant::now();
        t.update(start, &heard(0, 0));
        let late = start + Duration::from_secs(1);
        assert_eq!(t.write(late, 4), Duration::ZERO);
    }

    #[test]
    fn until_the_server_plays_all_that_was_written_is_still_to_come() {
        let server = FakeServer::new(usize::MAX);
        let (mut stream, _line) = server.stream();
        // The fake server asks for some at once.
        assert!(eventually(|| stream
            .timeline
            .written
            .load(Ordering::Relaxed)
            > 0));
        let written = stream.timeline.written.load(Ordering::Relaxed);
        let queued = Duration::from_secs_f64(written as f64 / SECOND as f64);
        let since = Instant::now();
        let start = Position::START;
        assert_eq!(server.ask(&mut stream, since, start), None);
        assert_eq!(stream.timeline.write(Instant::now(), 0), queued);
        let playing = Position {
            sink_ms: 60,
            playing: true,
            playing_for: 1,
            ..start
        };
        let first = server.ask(&mut stream, since, playing).unwrap();
        assert!(first >= 60, "{first}");
    }

    #[test]
    fn after_an_underrun_only_new_positions_count() {
        let server = FakeServer::new(usize::MAX);
        let (mut stream, _line) = server.stream();
        let since = Instant::now();
        let playing = Position {
            sink_ms: 20,
            playing: true,
            playing_for: SECOND as u64,
            ..Position::START
        };
        let first = server.ask(&mut stream, since, playing).unwrap();
        thread::sleep(Duration::from_millis(100));
        // The position stood still meanwhile.
        let again = Position {
            playing_for: 1,
            ..playing
        };
        let after = server.ask(&mut stream, since, again).unwrap();
        assert!(after >= first + 100, "{first} {after}");
    }

    #[test]
    fn after_a_change_of_the_default_sink_only_new_positions_count() {
        let server = FakeServer::new(usize::MAX);
        let (mut stream, _line) = server.stream();
        let since = Instant::now();
        let wired = Position {
            sink_ms: 20,
            playing: true,
            ..Position::START
        };
        let slow = Position {
            sink: 8,
            sink_ms: 220,
            ..wired
        };
        server.ask(&mut stream, since, wired).unwrap();
        server.ask(&mut stream, since, slow).unwrap();
        let after = server.ask(&mut stream, since, slow).unwrap();
        assert!(after >= 220, "{after}");
        // Asked again on the same sink the window fills as before.
        let same = server.ask(&mut stream, since, slow).unwrap();
        assert_eq!(same, after);
    }

    #[test]
    fn a_hung_server_with_a_full_queue_does_not_hold_up_quitting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native");
        let listener = UnixListener::bind(&path).unwrap();
        // SAFETY: a valid listening socket; this only makes its queue short.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let mut waiting = Vec::new();
        while let Ok(socket) = mio::net::UnixStream::connect(&path) {
            waiting.push(socket);
        }
        let line = Arc::new(Line::to(vec![path]));
        let (tx, rx) = mpsc::channel();
        let caller = line.clone();
        thread::spawn(move || tx.send(caller.begin().is_some()).unwrap());
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        line.quit();
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(false));
    }

    #[test]
    fn a_sink_with_an_unusual_channel_count_gets_stereo() {
        for (sink, channels) in [(1, 1), (2, 2), (3, 2), (4, 2), (6, 6), (7, 2), (8, 8)] {
            assert_eq!(channel_map(sink).num_channels(), channels);
        }
    }
}
