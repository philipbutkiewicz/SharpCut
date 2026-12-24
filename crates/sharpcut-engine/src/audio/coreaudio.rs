//! Exclusive mode on macOS: hog mode, the stream's physical format, and an IOProc.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, null};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use objc2_core_audio::*;
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
};
use objc2_core_foundation::{CFRetained, CFString};

use super::Lost;
use super::device::{HwDevice, HwDriver, HwError, HwStream, SharedSource};
use super::format::{HwFormat, SampleLayout};
use super::recovery::{Change, Journal, Physical};

const RATES: [u32; 11] = [
    32_000, 44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
];
const LPCM: u32 = 0x6c70_636d;
const FLOAT: u32 = 1 << 0;
const BIG_ENDIAN: u32 = 1 << 1;
const SIGNED: u32 = 1 << 2;
const NON_INTERLEAVED: u32 = 1 << 5;
const NON_MIXABLE: u32 = 1 << 6;
const CHANGE_TIMEOUT: Duration = Duration::from_millis(1500);
const SYSTEM: u32 = 1; // kAudioObjectSystemObject
/// Also what a default is that does not exist.
const NO_DEVICE: u32 = 0; // kAudioObjectUnknown
const GLOBAL: u32 = u32::from_be_bytes(*b"glob");
const OUTPUT: u32 = u32::from_be_bytes(*b"outp");

static RECOVERY: OnceLock<Journal> = OnceLock::new();
/// The default output while this process holds it: macOS reports another one then.
static HELD_DEFAULT: Mutex<Option<u32>> = Mutex::new(None);

fn address(selector: u32, scope: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: scope,
        mElement: kAudioObjectPropertyElementMain,
    }
}

/// `T` must be plain data of the property's type.
fn get<T: Copy>(object: u32, selector: u32, scope: u32) -> Option<T> {
    let address = address(selector, scope);
    let mut value: T = unsafe { zeroed() };
    let mut size = size_of::<T>() as u32;
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::from(&mut value).cast(),
        )
    };
    (status == 0 && size as usize == size_of::<T>()).then_some(value)
}

fn get_all<T: Copy>(object: u32, selector: u32, scope: u32) -> Vec<T> {
    let address = address(selector, scope);
    let mut size = 0u32;
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
        )
    };
    let len = size as usize / size_of::<T>();
    if status != 0 || len == 0 {
        return Vec::new();
    }
    let mut out: Vec<T> = Vec::with_capacity(len);
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            NonNull::from(&mut size),
            NonNull::new_unchecked(out.as_mut_ptr()).cast(),
        )
    };
    if status != 0 {
        return Vec::new();
    }
    // The list may have shrunk between the two calls.
    unsafe { out.set_len((size as usize / size_of::<T>()).min(len)) };
    out
}

fn set<T: Copy>(object: u32, selector: u32, scope: u32, value: &T) -> bool {
    let address = address(selector, scope);
    let status = unsafe {
        AudioObjectSetPropertyData(
            object,
            NonNull::from(&address),
            0,
            null(),
            size_of::<T>() as u32,
            NonNull::from(value).cast(),
        )
    };
    status == 0
}

fn string(object: u32, selector: u32, scope: u32) -> Option<String> {
    let raw: usize = get(object, selector, scope)?;
    let ptr = NonNull::new(raw as *mut CFString)?;
    // The property hands over a reference.
    Some(unsafe { CFRetained::from_raw(ptr) }.to_string())
}

fn streams(device: u32) -> Vec<u32> {
    get_all(device, kAudioDevicePropertyStreams, OUTPUT)
}

/// Named the way cpal names it, so that the stored setting means the same device.
fn name(device: u32) -> Option<String> {
    string(device, kAudioDevicePropertyDeviceNameCFString, OUTPUT)
}

fn held_default() -> Option<u32> {
    *HELD_DEFAULT.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_held_default(device: Option<u32>) {
    *HELD_DEFAULT.lock().unwrap_or_else(|e| e.into_inner()) = device;
}

fn default_output() -> Option<u32> {
    get::<u32>(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL)
        .filter(|&d| d != NO_DEVICE)
}

fn devices() -> Vec<u32> {
    get_all(SYSTEM, kAudioHardwarePropertyDevices, GLOBAL)
}

fn find(wanted: Option<&str>) -> Result<u32, HwError> {
    match wanted {
        None => held_default().or_else(default_output),
        Some(w) => devices()
            .into_iter()
            .find(|&d| !streams(d).is_empty() && name(d).as_deref() == Some(w)),
    }
    .ok_or(HwError::NotFound)
}

fn can_be_default(device: u32) -> bool {
    get::<u32>(device, kAudioDevicePropertyDeviceCanBeDefaultDevice, OUTPUT).is_some_and(|c| c != 0)
}

fn alive(device: u32) -> bool {
    get::<u32>(device, kAudioDevicePropertyDeviceIsAlive, GLOBAL).is_some_and(|a| a != 0)
}

/// The process holding the device, or -1.
fn holder(device: u32) -> i32 {
    get(device, kAudioDevicePropertyHogMode, GLOBAL).unwrap_or(-1)
}

fn release_hog(device: u32) {
    let own = std::process::id() as i32;
    if holder(device) != own {
        return;
    }
    set(device, kAudioDevicePropertyHogMode, GLOBAL, &-1i32);
    if holder(device) == own {
        set(device, kAudioDevicePropertyHogMode, GLOBAL, &own);
    }
}

fn physical(a: &AudioStreamBasicDescription) -> Physical {
    Physical {
        rate: a.mSampleRate,
        format_id: a.mFormatID,
        flags: a.mFormatFlags,
        bytes_per_packet: a.mBytesPerPacket,
        frames_per_packet: a.mFramesPerPacket,
        bytes_per_frame: a.mBytesPerFrame,
        channels: a.mChannelsPerFrame,
        bits: a.mBitsPerChannel,
    }
}

fn description(p: &Physical) -> AudioStreamBasicDescription {
    AudioStreamBasicDescription {
        mSampleRate: p.rate,
        mFormatID: p.format_id,
        mFormatFlags: p.flags,
        mBytesPerPacket: p.bytes_per_packet,
        mFramesPerPacket: p.frames_per_packet,
        mBytesPerFrame: p.bytes_per_frame,
        mChannelsPerFrame: p.channels,
        mBitsPerChannel: p.bits,
        mReserved: 0,
    }
}

/// `None` for what the IOProc cannot feed, such as non-mixable or big-endian formats.
fn layout(p: &Physical) -> Option<SampleLayout> {
    if p.format_id != LPCM
        || p.channels == 0
        || p.flags & (BIG_ENDIAN | NON_INTERLEAVED | NON_MIXABLE) != 0
    {
        return None;
    }
    let width = p.bytes_per_frame / p.channels;
    match (p.flags & FLOAT != 0, p.flags & SIGNED != 0, p.bits, width) {
        (true, _, 32, 4) => Some(SampleLayout::F32),
        (false, true, 16, 2) => Some(SampleLayout::I16),
        (false, true, 24, 3) => Some(SampleLayout::I24Packed),
        (false, true, 24, 4) => Some(SampleLayout::I24In32),
        (false, true, 32, 4) => Some(SampleLayout::I32),
        _ => None,
    }
}

fn hw_format(p: &Physical) -> Option<HwFormat> {
    Some(HwFormat {
        rate: p.rate as u32,
        channels: u16::try_from(p.channels).ok()?,
        layout: layout(p)?,
    })
}

fn available(stream: u32) -> Vec<AudioStreamRangedDescription> {
    get_all(stream, kAudioStreamPropertyAvailablePhysicalFormats, GLOBAL)
}

fn current(stream: u32) -> Option<Physical> {
    get::<AudioStreamBasicDescription>(stream, kAudioStreamPropertyPhysicalFormat, GLOBAL)
        .map(|a| physical(&a))
}

/// Each offered format at each rate it covers.
fn expand(ranged: &AudioStreamRangedDescription) -> Vec<Physical> {
    let range = ranged.mSampleRateRange;
    let mut rates: Vec<f64> = RATES
        .iter()
        .map(|&r| f64::from(r))
        .filter(|r| (range.mMinimum..=range.mMaximum).contains(r))
        .collect();
    if range.mMinimum == range.mMaximum && !rates.contains(&range.mMinimum) {
        rates.push(range.mMinimum);
    }
    rates
        .into_iter()
        .map(|rate| Physical {
            rate,
            ..physical(&ranged.mFormat)
        })
        .collect()
}

/// Sets the format and waits: CoreAudio applies it after the call returns.
fn set_format(device: u32, stream: u32, wanted: &Physical) -> bool {
    if current(stream).as_ref() == Some(wanted) {
        return true;
    }
    if !set(
        stream,
        kAudioStreamPropertyPhysicalFormat,
        GLOBAL,
        &description(wanted),
    ) {
        return false;
    }
    let start = Instant::now();
    while start.elapsed() < CHANGE_TIMEOUT && alive(device) {
        let done = current(stream).is_some_and(|c| {
            (c.rate, c.bits, c.channels) == (wanted.rate, wanted.bits, wanted.channels)
        });
        if done
            && get::<f64>(device, kAudioDevicePropertyNominalSampleRate, GLOBAL)
                == Some(wanted.rate)
        {
            return true;
        }
        sleep(Duration::from_millis(10));
    }
    false
}

/// The device taken for this process. Dropping puts back what it changed.
struct Claim {
    device: u32,
    uid: String,
    changed: Option<(u32, Change)>,
    /// Hogging moves the default output elsewhere, so it is put back afterwards.
    was_default: bool,
    moves: Arc<Moves>,
}

/// What the default did while it was held.
#[derive(Default)]
struct Moves {
    /// Where the hog moved it to, once the watch has seen it; zero until then.
    own: AtomicU32,
    /// The user has picked one since.
    chosen: AtomicBool,
}

impl Claim {
    fn take(device: u32) -> Result<Claim, HwError> {
        if holder(device) != -1 {
            return Err(HwError::Busy);
        }
        let was_default = default_output() == Some(device);
        let own = std::process::id() as i32;
        set(device, kAudioDevicePropertyHogMode, GLOBAL, &own);
        if holder(device) != own {
            return Err(if holder(device) == -1 {
                HwError::Failed
            } else {
                HwError::Busy
            });
        }
        if was_default {
            set_held_default(Some(device));
        }
        Ok(Claim {
            device,
            uid: string(device, kAudioDevicePropertyDeviceUID, GLOBAL).unwrap_or_default(),
            changed: None,
            was_default,
            moves: Arc::default(),
        })
    }

    fn change_format(&mut self, stream: u32, wanted: Physical) -> Result<(), HwError> {
        let now = current(stream).ok_or(HwError::Failed)?;
        // A note left by a run that died holds the format from before it.
        let previous = RECOVERY
            .get()
            .and_then(|j| j.get(&self.uid))
            .filter(|c| c.set == now)
            .map_or(now, |c| c.previous);
        let change = Change {
            previous,
            set: wanted,
        };
        if let Some(journal) = RECOVERY.get() {
            journal.put(&self.uid, change);
        }
        self.changed = Some((stream, change));
        set_format(self.device, stream, &wanted)
            .then_some(())
            .ok_or(HwError::Failed)
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut restored = true;
        if let Some((stream, change)) = self.changed {
            restored = alive(self.device) && set_format(self.device, stream, &change.previous);
        }
        release_hog(self.device);
        if restored && let Some(journal) = RECOVERY.get() {
            journal.remove(&self.uid);
        }
        if self.was_default {
            if alive(self.device) && restores(default_output(), self.device, &self.moves) {
                let device = self.device;
                set(
                    SYSTEM,
                    kAudioHardwarePropertyDefaultOutputDevice,
                    GLOBAL,
                    &device,
                );
                let start = Instant::now();
                while default_output() != Some(device) && start.elapsed() < CHANGE_TIMEOUT {
                    sleep(Duration::from_millis(10));
                }
            }
            set_held_default(None);
        }
    }
}

struct Io {
    source: SharedSource,
    channels: u32,
    rate: f64,
    /// Device and stream latency, on top of what the time stamps say.
    latency_frames: u32,
}

unsafe extern "C-unwind" fn io_proc(
    _device: u32,
    now: NonNull<AudioTimeStamp>,
    _input: NonNull<AudioBufferList>,
    _input_time: NonNull<AudioTimeStamp>,
    mut output: NonNull<AudioBufferList>,
    output_time: NonNull<AudioTimeStamp>,
    data: *mut c_void,
) -> i32 {
    // SAFETY: `data` is the `Io` that outlives the IOProc, and CoreAudio calls it
    // from one thread at a time with `mNumberBuffers` buffers of f32.
    unsafe {
        let io = &*data.cast::<Io>();
        let list = output.as_mut();
        let first = (&raw mut list.mBuffers).cast::<AudioBuffer>();
        for i in 0..list.mNumberBuffers as usize {
            let buffer = &*first.add(i);
            if buffer.mData.is_null() {
                continue;
            }
            let out = std::slice::from_raw_parts_mut(
                buffer.mData.cast::<f32>(),
                buffer.mDataByteSize as usize / size_of::<f32>(),
            );
            let source = (i == 0 && buffer.mNumberChannels == io.channels)
                .then(|| io.source.try_lock().ok())
                .flatten();
            let Some(mut source) = source else {
                out.fill(0.0);
                continue;
            };
            let ahead = AudioConvertHostTimeToNanos(output_time.as_ref().mHostTime)
                .saturating_sub(AudioConvertHostTimeToNanos(now.as_ref().mHostTime));
            let latency = Duration::from_nanos(ahead)
                + Duration::from_secs_f64(f64::from(io.latency_frames) / io.rate);
            source.render(out, latency);
        }
    }
    0
}

/// Removing a listener does not wait for a call already under way, and unplugging
/// is what closes the stream. So the listener gets a token, never a pointer.
static WATCHED: Mutex<BTreeMap<usize, Watched>> = Mutex::new(BTreeMap::new());

struct Watched {
    /// `NO_DEVICE` while there is nothing to move from: then any default is news.
    device: u32,
    /// The stream did not open. Only the listener is left.
    alone: bool,
    /// On the system default, rather than a device by name.
    follow: bool,
    held: Option<Held>,
    lost: Arc<Lost>,
    looks: u64,
}

/// A default this process hogs, which moves the system default by itself.
struct Held {
    moves: Arc<Moves>,
    /// Where the default was seen last.
    seen: u32,
}

impl Held {
    /// With no other device to move to, the hog has nothing to move: `moves.own` says so.
    fn new(device: u32, movable: bool, moves: Arc<Moves>) -> Held {
        if !movable {
            moves.own.store(device, Ordering::SeqCst);
        }
        Held {
            moves,
            seen: device,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Report {
    Lost,
    Moved,
    /// Moved because the device followed is gone.
    Successor,
}

fn watched() -> std::sync::MutexGuard<'static, BTreeMap<usize, Watched>> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a stream on `device` has to report, from how things are now.
///
/// A default device can be dead while the system still names it: nothing is said until the
/// default has moved on, so that whoever reopens gets the successor.
fn judge(
    alive: bool,
    default: Option<u32>,
    device: u32,
    follow: bool,
    held: Option<&mut Held>,
    seen_alive: bool,
) -> Option<Report> {
    if !follow {
        return (!alive).then_some(Report::Lost);
    }
    let Some(now) = default else {
        return (!alive && device != NO_DEVICE).then_some(Report::Lost);
    };
    if !alive {
        return (now != device).then_some(Report::Successor);
    }
    let Some(held) = held else {
        return (now != device).then_some(Report::Moved);
    };
    if now == device {
        held.seen = now;
        return None;
    }
    let first = held
        .moves
        .own
        .compare_exchange(0, now, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok();
    // With the parked default gone, the system picks the next one by itself.
    if !seen_alive {
        held.moves.own.store(now, Ordering::SeqCst);
    }
    let moved = seen_alive && !first && now != held.seen;
    if moved {
        held.moves.chosen.store(true, Ordering::SeqCst);
    }
    held.seen = now;
    moved.then_some(Report::Moved)
}

/// Whether giving a held default back would undo nothing the user chose since.
fn restores(default: Option<u32>, device: u32, moves: &Moves) -> bool {
    let own = moves.own.load(Ordering::SeqCst);
    !moves.chosen.load(Ordering::SeqCst)
        && default.is_none_or(|d| own == 0 || d == own || d == device)
}

/// One look at the system for the listener `token`.
struct Look {
    number: u64,
    device: u32,
    /// Where the held default was seen last.
    seen: Option<u32>,
}

fn look(token: usize) -> Option<Look> {
    let mut watched = watched();
    let w = watched.get_mut(&token)?;
    w.looks += 1;
    Some(Look {
        number: w.looks,
        device: w.device,
        seen: w.held.as_ref().map(|h| h.seen),
    })
}

fn act(token: usize, look: Look, alive: bool, default: Option<u32>, seen_alive: bool) {
    let report = watched().get_mut(&token).and_then(|w| {
        // A later look has read the system since, or will act.
        if w.looks != look.number {
            return None;
        }
        let held = w.held.as_mut();
        let report = judge(alive, default, look.device, w.follow, held, seen_alive);
        // Should the same device come back as the default, it is to be tried again.
        if w.follow && default.is_none() && (w.alone || !alive) {
            w.device = NO_DEVICE;
        }
        Some((report?, w.lost.clone()))
    });
    match report {
        Some((Report::Lost, lost)) => lost.fire(),
        Some((Report::Moved, lost)) => lost.moved(),
        Some((Report::Successor, lost)) => lost.successor(),
        None => {}
    }
}

fn check(token: usize) {
    let Some(at) = look(token) else {
        return;
    };
    // Asked between the locks: the lock must not be held into the system.
    let (alive_now, default) = (alive(at.device), default_output());
    let seen_alive = at.seen.is_none_or(alive);
    act(token, at, alive_now, default, seen_alive);
}

unsafe extern "C-unwind" fn changed(
    _object: u32,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    data: *mut c_void,
) -> i32 {
    check(data as usize);
    0
}

/// Reports when the device goes away and, on the default, when that is another one.
pub(super) struct Watch {
    token: usize,
    listening: Vec<(u32, u32)>,
}

impl Watch {
    fn new(device: u32, follow: bool, held: Option<Held>, lost: Arc<Lost>) -> Watch {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let watched_device = Watched {
            device,
            alone: false,
            follow,
            held,
            lost,
            looks: 0,
        };
        watched().insert(token, watched_device);
        let mut wanted = vec![(device, kAudioDevicePropertyDeviceIsAlive)];
        if follow {
            wanted.push((SYSTEM, kAudioHardwarePropertyDefaultOutputDevice));
        }
        wanted.retain(|&(object, selector)| {
            let address = address(selector, GLOBAL);
            // SAFETY: the data is a number the listener never dereferences.
            unsafe {
                AudioObjectAddPropertyListener(
                    object,
                    NonNull::from(&address),
                    Some(changed),
                    token as *mut c_void,
                ) == 0
            }
        });
        Watch {
            token,
            listening: wanted,
        }
    }

    /// Goes on listening although the stream did not open.
    pub(super) fn without_stream(self) -> Watch {
        let lost = watched().get_mut(&self.token).map(|w| {
            w.alone = true;
            w.lost.clone()
        });
        if let Some(lost) = lost {
            lost.given_up();
        }
        // A move told before this may have been taken for the output's own.
        check(self.token);
        self
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        for &(object, selector) in &self.listening {
            let address = address(selector, GLOBAL);
            // SAFETY: the same listener and data as were added.
            unsafe {
                AudioObjectRemovePropertyListener(
                    object,
                    NonNull::from(&address),
                    Some(changed),
                    self.token as *mut c_void,
                )
            };
        }
        let watched = watched().remove(&self.token);
        drop(watched);
    }
}

/// For a stream of the system mixer on `name`, or on the default. Made before the stream
/// picks its device, so that no change falls between the two.
pub(super) fn watch_output(name: Option<&str>, lost: Arc<Lost>) -> Option<Watch> {
    // What cpal opens: `find` names a hogged default, and a follower would never settle on it.
    let device = match name {
        // Without one the open fails, and the first to appear is told.
        None => default_output().unwrap_or(NO_DEVICE),
        Some(_) => find(name).ok()?,
    };
    let watch = Watch::new(device, name.is_none(), None, lost);
    check(watch.token);
    Some(watch)
}

/// Field order is drop order: stop the callbacks, then give the device back.
struct Stream {
    _watch: Watch,
    _running: Running,
    _claim: Claim,
}

struct Running {
    device: u32,
    proc_id: AudioDeviceIOProcID,
    io: Box<Io>,
}

impl Running {
    fn data(&mut self) -> *mut c_void {
        std::ptr::from_mut::<Io>(&mut self.io).cast()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.proc_id.is_some() {
            unsafe {
                AudioDeviceStop(self.device, self.proc_id);
                AudioDeviceDestroyIOProcID(self.device, self.proc_id);
            }
        }
    }
}

impl HwStream for Stream {}

pub(super) struct CoreAudio;

impl HwDriver for CoreAudio {
    fn default_name(&self) -> Option<String> {
        held_default().or_else(default_output).and_then(name)
    }

    fn device(&self, wanted: Option<&str>) -> Result<HwDevice, HwError> {
        let device = find(wanted)?;
        let Some(&stream) = streams(device).first() else {
            return Err(HwError::Failed);
        };
        Ok(HwDevice {
            formats: available(stream)
                .iter()
                .flat_map(expand)
                .filter_map(|p| hw_format(&p))
                .collect(),
            current: current(stream).as_ref().and_then(hw_format),
        })
    }

    fn open(
        &self,
        wanted: Option<&str>,
        format: HwFormat,
        source: SharedSource,
    ) -> Result<Box<dyn HwStream>, HwError> {
        let device = find(wanted)?;
        let stream = *streams(device).first().ok_or(HwError::Failed)?;
        let physical_format = available(stream)
            .iter()
            .flat_map(expand)
            .find(|p| hw_format(p) == Some(format))
            .ok_or(HwError::Failed)?;
        let mut claim = Claim::take(device)?;
        let lost = source
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .lost_handle();
        let held = (wanted.is_none() && claim.was_default).then(|| {
            let movable = devices()
                .into_iter()
                .any(|d| d != device && can_be_default(d));
            Held::new(device, movable, claim.moves.clone())
        });
        if claim.was_default {
            lost.system_moves_default();
        }
        // Listens before the slow format change, so that a choice made during it is seen.
        // A local after `claim`, so that a failed open stops listening before it gives back.
        let watch = Watch::new(device, wanted.is_none(), held, lost);
        check(watch.token);
        claim.change_format(stream, physical_format)?;

        let fed =
            get::<AudioStreamBasicDescription>(stream, kAudioStreamPropertyVirtualFormat, GLOBAL)
                .is_some_and(|a| {
                    let p = physical(&a);
                    layout(&p) == Some(SampleLayout::F32)
                        && p.channels == u32::from(format.channels)
                        && p.rate == f64::from(format.rate)
                });
        if !fed {
            return Err(HwError::Failed);
        }

        let latency_frames = get::<u32>(device, kAudioDevicePropertyLatency, OUTPUT).unwrap_or(0)
            + get::<u32>(stream, kAudioStreamPropertyLatency, GLOBAL).unwrap_or(0);
        let mut running = Running {
            device,
            proc_id: None,
            io: Box::new(Io {
                source: source.clone(),
                channels: u32::from(format.channels),
                rate: f64::from(format.rate),
                latency_frames,
            }),
        };
        let data = running.data();
        unsafe {
            let status = AudioDeviceCreateIOProcID(
                device,
                Some(io_proc),
                data,
                NonNull::from(&mut running.proc_id),
            );
            if status != 0 || AudioDeviceStart(device, running.proc_id) != 0 {
                return Err(HwError::Failed);
            }
        }
        Ok(Box::new(Stream {
            _watch: watch,
            _running: running,
            _claim: claim,
        }))
    }
}

/// Puts back the noted formats of devices nobody else holds.
fn restore(journal: &Journal) {
    let left = journal.load();
    if left.is_empty() {
        return;
    }
    let own = std::process::id() as i32;
    for device in devices() {
        let Some(uid) = string(device, kAudioDevicePropertyDeviceUID, GLOBAL) else {
            continue;
        };
        let (Some(change), Some(&stream)) = (left.get(&uid), streams(device).first()) else {
            continue;
        };
        let holder = holder(device);
        let held = holder != -1 && holder != own;
        let Some(now) = current(stream) else {
            continue;
        };
        if change.should_restore(&now, held) {
            if set_format(device, stream, &change.previous) {
                journal.remove(&uid);
            }
        } else if !held {
            journal.remove(&uid);
        }
        release_hog(device);
    }
}

/// For a quit that ends the process without unwinding, such as the native menu's.
extern "C" fn at_exit() {
    if let Some(journal) = RECOVERY.get() {
        restore(journal);
    }
}

/// Where to note changed formats; also undoes what an earlier run left behind.
pub(super) fn recover(journal: Journal) {
    let journal = RECOVERY.get_or_init(|| {
        // SAFETY: `at_exit` is a plain function that does not unwind into C.
        unsafe { libc::atexit(at_exit) };
        journal
    });
    restore(journal);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::super::AudioFeed;
    use super::*;

    fn pcm(flags: u32, bits: u32, width: u32) -> Physical {
        Physical {
            rate: 48_000.0,
            format_id: LPCM,
            flags,
            bytes_per_packet: width * 2,
            frames_per_packet: 1,
            bytes_per_frame: width * 2,
            channels: 2,
            bits,
        }
    }

    #[test]
    fn stream_descriptions_map_to_layouts() {
        use SampleLayout::*;
        for (p, want) in [
            (pcm(FLOAT, 32, 4), Some(F32)),
            (pcm(SIGNED, 16, 2), Some(I16)),
            (pcm(SIGNED, 24, 3), Some(I24Packed)),
            (pcm(SIGNED, 24, 4), Some(I24In32)),
            (pcm(SIGNED, 32, 4), Some(I32)),
            (pcm(SIGNED | NON_MIXABLE, 24, 3), None),
            (pcm(SIGNED | BIG_ENDIAN, 16, 2), None),
            (pcm(0, 8, 1), None),
        ] {
            assert_eq!(layout(&p), want, "{p:?}");
        }
    }

    #[test]
    fn a_rate_range_expands_to_the_standard_rates_in_it() {
        let ranged = |min, max| AudioStreamRangedDescription {
            mFormat: description(&pcm(SIGNED, 16, 2)),
            mSampleRateRange: objc2_core_audio_types::AudioValueRange {
                mMinimum: min,
                mMaximum: max,
            },
        };
        let rates = |r: &AudioStreamRangedDescription| -> Vec<f64> {
            expand(r).iter().map(|p| p.rate).collect()
        };
        assert_eq!(rates(&ranged(44_100.0, 48_000.0)), [44_100.0, 48_000.0]);
        assert_eq!(rates(&ranged(22_050.0, 22_050.0)), [22_050.0]);
    }

    /// A device's reports, counted as (lost, moved).
    fn counted() -> (Arc<Lost>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (lost, moved) = <(Arc<AtomicUsize>, Arc<AtomicUsize>)>::default();
        let (l, m) = (lost.clone(), moved.clone());
        let on_lost = Box::new(move || {
            l.fetch_add(1, Ordering::SeqCst);
        });
        let (_, mut feed) = AudioFeed::new(crate::clock::PlaybackClock::new(), 1, on_lost);
        feed.on_default_moved(Box::new(move |_| {
            m.fetch_add(1, Ordering::SeqCst);
        }));
        (feed.lost.clone(), lost, moved)
    }

    /// The device may go before it ever played: that is no move of its own.
    #[test]
    fn a_dead_device_moved_away_from_is_told_as_no_doing_of_its_own() {
        if default_output().is_none() {
            return;
        }
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = told.clone();
        let (_, mut feed) = AudioFeed::new(crate::clock::PlaybackClock::new(), 1, Box::new(|| {}));
        feed.on_default_moved(Box::new(move |unasked| sink.lock().unwrap().push(unasked)));
        feed.lost.system_moves_default();
        let watch = Watch::new(0, true, None, feed.lost.clone());
        fire(watch.token);
        assert_eq!(*told.lock().unwrap(), [false]);
    }

    // No device has id 0, so it reads as gone and nothing real is touched.
    fn fire(token: usize) {
        let at = address(kAudioDevicePropertyDeviceIsAlive, GLOBAL);
        unsafe { changed(0, 1, NonNull::from(&at), token as *mut c_void) };
    }

    #[test]
    fn a_listener_that_fires_after_its_stream_is_gone_reaches_nothing() {
        let (report, lost, _) = counted();
        let dropped = Watch::new(0, false, None, report.clone());
        let token = dropped.token;
        drop(dropped);
        assert_eq!(Arc::strong_count(&report), 1);
        fire(token);
        assert_eq!(lost.load(Ordering::SeqCst), 0);

        let live = Watch::new(0, false, None, report);
        fire(live.token);
        fire(live.token);
        assert_eq!(lost.load(Ordering::SeqCst), 1);

        // On the default: the dead one is moved from, where there is another.
        if default_output().is_some() {
            let (report, lost, moved) = counted();
            let live = Watch::new(0, true, None, report);
            fire(live.token);
            let got = (lost.load(Ordering::SeqCst), moved.load(Ordering::SeqCst));
            assert_eq!(got, (0, 1));
        }
    }

    #[test]
    fn what_a_notification_means_for_a_stream() {
        use Report::{Lost, Moved, Successor};
        for (alive, default, follow, want) in [
            // A chosen device only matters when it dies.
            (true, Some(6), false, None),
            (false, Some(5), false, Some(Lost)),
            // The default changes to the device in use.
            (true, Some(5), true, None),
            (true, Some(6), true, Some(Moved)),
            (true, None, true, None),
            // Dead, but still named as the default.
            (false, Some(5), true, None),
            (false, Some(6), true, Some(Successor)),
            (false, None, true, Some(Lost)),
        ] {
            let got = judge(alive, default, 5, follow, None, true);
            assert_eq!(got, want, "{alive} {default:?} {follow}");
        }
    }

    /// An exclusive stream of this process holds "the default" while the system names another.
    #[test]
    fn a_follower_watches_the_default_the_system_names_not_a_held_one() {
        if default_output().is_none() {
            return;
        }
        let (report, lost, moved) = counted();
        set_held_default(Some(0));
        let watch = watch_output(None, report);
        set_held_default(None);
        assert!(watch.is_some());
        let got = (lost.load(Ordering::SeqCst), moved.load(Ordering::SeqCst));
        assert_eq!(got, (0, 0));
    }

    /// Hogging the default makes the system move it: that move is not the user's.
    #[test]
    fn a_held_default_does_not_follow_its_own_move() {
        use Report::{Lost, Moved};
        let mut held = Held::new(5, true, Arc::default());
        let mut at = |alive, default| judge(alive, default, 5, true, Some(&mut held), true);
        // Not moved yet, moved by the hog, told again.
        assert_eq!(at(true, Some(5)), None);
        assert_eq!(at(true, Some(6)), None);
        assert_eq!(at(true, Some(6)), None);
        // The user picks another one, and then the first one again.
        assert_eq!(at(true, Some(7)), Some(Moved));
        assert_eq!(at(true, Some(7)), None);
        assert_eq!(at(true, Some(5)), None);
        assert_eq!(at(true, Some(6)), Some(Moved));
        // The held device dies while the default stays put.
        assert_eq!(at(false, Some(6)), Some(Report::Successor));
        assert_eq!(at(false, None), Some(Lost));
        assert_eq!(held.moves.own.load(Ordering::SeqCst), 6);

        // Nowhere to move it to: the next change is the user's.
        let mut alone = Held::new(5, false, Arc::default());
        let got = judge(true, Some(8), 5, true, Some(&mut alone), true);
        assert_eq!(got, Some(Moved));
    }

    #[test]
    fn a_choice_reported_is_not_undone_on_release() {
        // The user picks the held device, then the one the hog had parked the default on.
        let moves = Arc::new(Moves::default());
        let mut held = Held::new(5, true, moves.clone());
        let mut at = |default| judge(true, Some(default), 5, true, Some(&mut held), true);
        assert_eq!(at(6), None);
        assert_eq!(at(5), None);
        assert_eq!(at(6), Some(Report::Moved));
        assert!(!restores(Some(6), 5, &moves));

        // Picks a third, then the parked one while the device is being closed.
        let moves = Arc::new(Moves::default());
        let mut held = Held::new(5, true, moves.clone());
        let mut at = |default| judge(true, Some(default), 5, true, Some(&mut held), true);
        assert_eq!(at(6), None);
        assert_eq!(at(7), Some(Report::Moved));
        assert!(!restores(Some(6), 5, &moves));
    }

    #[test]
    fn a_parked_default_that_disappears_is_not_the_users_choice() {
        let moves = Arc::new(Moves::default());
        let mut held = Held::new(5, true, moves.clone());
        let mut at =
            |default, seen_alive| judge(true, Some(default), 5, true, Some(&mut held), seen_alive);
        assert_eq!(at(6, true), None);
        // Headphones off: the system moves on by itself, and may do so again.
        assert_eq!(at(7, false), None);
        assert_eq!(at(8, false), None);
        assert!(restores(Some(8), 5, &moves));
        assert_eq!(at(9, true), Some(Report::Moved));
        assert!(!restores(Some(9), 5, &moves));
    }

    fn acts(watch: &Watch, alive: bool, default: Option<u32>) {
        let at = look(watch.token).unwrap();
        act(watch.token, at, alive, default, true);
    }

    #[test]
    fn a_device_that_comes_back_as_the_default_is_news() {
        for (alone, alive) in [(true, true), (true, false), (false, false)] {
            let (report, _, moved) = counted();
            let watch = Watch::new(0, true, None, report);
            let count = || moved.load(Ordering::SeqCst);
            watched().get_mut(&watch.token).unwrap().alone = alone;
            watched().get_mut(&watch.token).unwrap().device = 5;
            acts(&watch, alive, Some(5));
            assert_eq!(count(), 0);
            acts(&watch, alive, None);
            assert_eq!(count(), 0);
            // With no device to look at, it reads as gone.
            acts(&watch, false, Some(5));
            assert_eq!(count(), 1, "{alone} {alive}");
        }
        // A stream that plays on is left alone.
        let (report, lost, moved) = counted();
        let watch = Watch::new(0, true, None, report);
        watched().get_mut(&watch.token).unwrap().device = 5;
        acts(&watch, true, None);
        acts(&watch, true, Some(5));
        let got = (lost.load(Ordering::SeqCst), moved.load(Ordering::SeqCst));
        assert_eq!(got, (0, 0));
    }

    #[test]
    fn without_any_default_nothing_is_lost_and_the_first_is_news() {
        let (report, lost, moved) = counted();
        let watch = Watch::new(NO_DEVICE, true, None, report);
        acts(&watch, false, None);
        acts(&watch, false, Some(5));
        let got = (lost.load(Ordering::SeqCst), moved.load(Ordering::SeqCst));
        assert_eq!(got, (0, 1));
    }

    #[test]
    fn once_the_open_has_failed_a_moved_default_is_the_users_doing() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = told.clone();
        let (_, mut feed) = AudioFeed::new(crate::clock::PlaybackClock::new(), 1, Box::new(|| {}));
        feed.on_default_moved(Box::new(move |unasked| sink.lock().unwrap().push(unasked)));
        feed.lost.system_moves_default();
        let Some(now) = default_output() else {
            return;
        };
        let watch = Watch::new(now, true, None, feed.lost.clone());
        acts(&watch, true, Some(now + 1));
        assert_eq!(told.lock().unwrap().split_off(0), [true]);
        let watch = watch.without_stream();
        assert!(told.lock().unwrap().is_empty());
        acts(&watch, true, Some(now + 1));
        assert_eq!(*told.lock().unwrap(), [false]);
    }

    /// Two threads look: the one that started first may act last.
    #[test]
    fn a_look_overtaken_by_a_later_one_changes_nothing() {
        let (report, _, moved) = counted();
        let moves = Moves {
            own: AtomicU32::new(9),
            ..Moves::default()
        };
        let held = Held::new(0, true, Arc::new(moves));
        let watch = Watch::new(0, true, Some(held), report);
        let early = look(watch.token).unwrap();
        let late = look(watch.token).unwrap();
        act(watch.token, late, true, Some(7), true);
        act(watch.token, early, true, Some(0), true);
        assert_eq!(moved.load(Ordering::SeqCst), 1);
        let again = look(watch.token).unwrap();
        assert_eq!(again.seen, Some(7));
    }

    #[test]
    fn releasing_a_held_default_leaves_the_users_choice() {
        for (default, own_move, want) in [
            // Where the hog put it, or where it was.
            (Some(6), 6, true),
            (Some(5), 6, true),
            (None, 6, true),
            // The user's choice since.
            (Some(7), 6, false),
            // Nothing watched it move.
            (Some(7), 0, true),
            // There was nowhere to move it, so this is the user's.
            (Some(8), 5, false),
        ] {
            let moves = Moves {
                own: AtomicU32::new(own_move),
                ..Moves::default()
            };
            assert_eq!(restores(default, 5, &moves), want, "{default:?} {own_move}");
        }
    }

    /// Reads only; prints what exclusive mode would offer on this machine.
    #[test]
    #[ignore]
    fn probe_lists_formats() {
        for d in devices().into_iter().filter(|&d| !streams(d).is_empty()) {
            let name = name(d).unwrap_or_default();
            let got = CoreAudio.device(Some(&name)).unwrap();
            println!(
                "{name} (default: {}, streams: {}, held by: {})\n  current: {:?}",
                default_output() == Some(d),
                streams(d).len(),
                holder(d),
                got.current
            );
            for f in got.formats {
                println!("  {} Hz, {} ch, {:?}", f.rate, f.channels, f.layout);
            }
        }
    }
}
