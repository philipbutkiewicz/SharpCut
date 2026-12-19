//! Exclusive mode on macOS: hog mode, the stream's physical format, and an IOProc.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{NonNull, null};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread::sleep;
use std::time::{Duration, Instant};

use objc2_core_audio::*;
use objc2_core_audio_types::{
    AudioBuffer, AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp,
};
use objc2_core_foundation::{CFRetained, CFString};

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
    get::<u32>(SYSTEM, kAudioHardwarePropertyDefaultOutputDevice, GLOBAL).filter(|&d| d != 0)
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
            if alive(self.device) {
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
static WATCHED: Mutex<BTreeMap<usize, SharedSource>> = Mutex::new(BTreeMap::new());

fn watched() -> std::sync::MutexGuard<'static, BTreeMap<usize, SharedSource>> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C-unwind" fn alive_changed(
    device: u32,
    _count: u32,
    _addresses: NonNull<AudioObjectPropertyAddress>,
    data: *mut c_void,
) -> i32 {
    if !alive(device) {
        let source = watched().get(&(data as usize)).cloned();
        if let Some(source) = source {
            source.lock().unwrap_or_else(|e| e.into_inner()).lost();
        }
    }
    0
}

/// Reports `source` lost when the device goes away.
struct Watch {
    device: u32,
    token: usize,
    listening: bool,
}

impl Watch {
    fn new(device: u32, source: SharedSource) -> Watch {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        watched().insert(token, source);
        let address = address(kAudioDevicePropertyDeviceIsAlive, GLOBAL);
        // SAFETY: the data is a number the listener never dereferences.
        let listening = unsafe {
            AudioObjectAddPropertyListener(
                device,
                NonNull::from(&address),
                Some(alive_changed),
                token as *mut c_void,
            )
        } == 0;
        Watch {
            device,
            token,
            listening,
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.listening {
            let address = address(kAudioDevicePropertyDeviceIsAlive, GLOBAL);
            // SAFETY: the same listener and data as were added.
            unsafe {
                AudioObjectRemovePropertyListener(
                    self.device,
                    NonNull::from(&address),
                    Some(alive_changed),
                    self.token as *mut c_void,
                )
            };
        }
        let source = watched().remove(&self.token);
        drop(source);
    }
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
            _watch: Watch::new(device, source),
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

    #[test]
    fn a_listener_that_fires_after_its_stream_is_gone_reaches_nothing() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::super::device::Source;
        use super::super::{AudioFeed, AudioFormat, Renderer, Shared};

        let fired = Arc::new(AtomicUsize::new(0));
        let source = || {
            let count = fired.clone();
            let on_lost = Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            });
            let (_, feed) = AudioFeed::new(crate::clock::PlaybackClock::new(), 1, on_lost);
            let format = AudioFormat {
                sample_rate: 48_000,
                channels: 2,
            };
            Arc::new(Mutex::new(Source {
                renderer: Renderer::new(feed, Shared::new(), format),
                dither: None,
            }))
        };
        // No device has id 0, so it reads as gone and nothing real is touched.
        let fire = |token: usize| {
            let at = address(kAudioDevicePropertyDeviceIsAlive, GLOBAL);
            unsafe { alive_changed(0, 1, NonNull::from(&at), token as *mut c_void) };
        };

        let gone = source();
        let watch = Watch::new(0, gone.clone());
        let token = watch.token;
        drop(watch);
        assert_eq!(Arc::strong_count(&gone), 1);
        fire(token);
        assert_eq!(fired.load(Ordering::SeqCst), 0);

        let watch = Watch::new(0, source());
        fire(watch.token);
        assert_eq!(fired.load(Ordering::SeqCst), 1);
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
