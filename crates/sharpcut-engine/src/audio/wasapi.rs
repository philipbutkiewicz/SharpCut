//! Exclusive mode on Windows: event-driven WASAPI on a thread of its own.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED, AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, DEVICE_STATE, DEVICE_STATE_ACTIVE, EDataFlow, ERole,
    IAudioClient, IAudioClock, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator,
    PKEY_AudioEngine_DeviceFormat, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
    eConsole, eRender,
};
use windows::Win32::Media::KernelStreaming::{KSDATAFORMAT_SUBTYPE_PCM, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::{VT_BLOB, VT_LPWSTR};
use windows::core::{PCWSTR, implement, w};

use super::device::{HwDevice, HwDriver, HwError, HwStream, SharedSource};
use super::format::{HwFormat, SampleLayout, encode};
use super::{Lost, Seen};

const RATES: [u32; 10] = [
    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000, 705_600, 768_000,
];
const LAYOUTS: [SampleLayout; 5] = [
    SampleLayout::I16,
    SampleLayout::I24Packed,
    SampleLayout::I24In32,
    SampleLayout::I32,
    SampleLayout::F32,
];
/// 100 ns units.
const SECOND: f64 = 10_000_000.0;
const WAIT_MILLIS: u32 = 200;
const MAX_MISSED_EVENTS: u32 = 10;

/// What each device offered last, in case it will not say while it is held.
static SEEN: Mutex<BTreeMap<String, Vec<HwFormat>>> = Mutex::new(BTreeMap::new());

/// Declare before any COM object, so that it is dropped after them.
struct Com(bool);

impl Com {
    fn new() -> Com {
        // RPC_E_CHANGED_MODE means the thread already has COM, and is not ours to undo.
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn hw_error(e: windows::core::Error) -> HwError {
    if e.code() == AUDCLNT_E_DEVICE_IN_USE {
        HwError::Busy
    } else {
        HwError::Failed
    }
}

fn property<R>(
    device: &IMMDevice,
    key: &PROPERTYKEY,
    read: impl FnOnce(&PROPVARIANT) -> Option<R>,
) -> Option<R> {
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let mut value = store.GetValue(key).ok()?;
        let out = read(&value);
        let _ = PropVariantClear(&mut value);
        out
    }
}

fn text(device: &IMMDevice, key: &PROPERTYKEY) -> Option<String> {
    property(device, key, |value| unsafe {
        let v = &value.Anonymous.Anonymous;
        if v.vt != VT_LPWSTR {
            return None;
        }
        v.Anonymous.pwszVal.to_string().ok()
    })
}

/// Named the way cpal names it, so that the stored setting means the same device.
fn name(device: &IMMDevice) -> Option<String> {
    text(device, &PKEY_Device_DeviceDesc).or_else(|| text(device, &PKEY_Device_FriendlyName))
}

fn find(wanted: Option<&str>) -> Result<IMMDevice, HwError> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(hw_error)?;
        let Some(wanted) = wanted else {
            return enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .map_err(|_| HwError::NotFound);
        };
        let all = enumerator
            .EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)
            .map_err(hw_error)?;
        (0..all.GetCount().map_err(hw_error)?)
            .filter_map(|i| all.Item(i).ok())
            .find(|d| name(d).as_deref() == Some(wanted))
            .ok_or(HwError::NotFound)
    }
}

/// Told by the system, on a thread of its own, which device is the default.
#[implement(IMMNotificationClient)]
struct DefaultClient(Arc<Follower>);

struct Follower {
    /// The id of the default, at first the one that the stream is opened on.
    seen: Mutex<Seen<String>>,
    lost: Arc<Lost>,
}

impl Follower {
    /// No id means no device is left. The stream reports that itself.
    fn now(&self, id: Option<String>) {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        let moved = seen.moves_to(id);
        drop(seen);
        if moved {
            self.lost.moved();
        }
    }
}

/// A callback must not block or call into the device API: it compares and sends a message.
impl IMMNotificationClient_Impl for DefaultClient_Impl {
    fn OnDeviceStateChanged(&self, _: &PCWSTR, _: DEVICE_STATE) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceAdded(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDeviceRemoved(&self, _: &PCWSTR) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnDefaultDeviceChanged(
        &self,
        flow: EDataFlow,
        role: ERole,
        id: &PCWSTR,
    ) -> windows::core::Result<()> {
        if flow == eRender && role == eConsole {
            let id = (!id.is_null()).then(|| unsafe { id.to_string() }.ok());
            self.0.now(id.flatten());
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _: &PCWSTR, _: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

fn default_id(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    unsafe {
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let id = device.GetId().ok()?;
        let out = id.to_string().ok();
        CoTaskMemFree(Some(id.0.cast_const().cast()));
        out
    }
}

/// Reports when the default is another device, also without a stream. Drop it after the stream
/// it watches for.
pub(super) struct DefaultWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
    // Last: after the objects above.
    _com: Com,
}

impl Drop for DefaultWatch {
    fn drop(&mut self) {
        let _ = unsafe {
            self.enumerator
                .UnregisterEndpointNotificationCallback(&self.client)
        };
    }
}

/// Made before the stream picks its device, so that no change falls between the two.
pub(super) fn watch_default(lost: Arc<Lost>) -> Option<DefaultWatch> {
    let com = Com::new();
    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()?;
    let follower = Arc::new(Follower {
        seen: Mutex::new(Seen(default_id(&enumerator))),
        lost,
    });
    let client: IMMNotificationClient = DefaultClient(follower.clone()).into();
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }.ok()?;
    let watch = DefaultWatch {
        enumerator,
        client,
        _com: com,
    };
    // A change before the registration is not told.
    follower.now(default_id(&watch.enumerator));
    Some(watch)
}

fn activate(device: &IMMDevice) -> Result<IAudioClient, HwError> {
    unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }.map_err(hw_error)
}

fn channel_mask(channels: u16, mix: Option<(u16, u32)>) -> u32 {
    match (channels, mix) {
        (n, Some((m, mask))) if n == m && mask != 0 => mask,
        (1, _) => 0x4,
        (2, _) => 0x3,
        (n, _) => (1u32 << n.min(18)) - 1,
    }
}

fn wave(format: HwFormat, mix: Option<(u16, u32)>) -> WAVEFORMATEXTENSIBLE {
    let bytes = format.layout.bytes() as u16;
    let block = format.channels * bytes;
    let valid = if format.layout == SampleLayout::I24In32 {
        24
    } else {
        bytes * 8
    };
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
            nChannels: format.channels,
            nSamplesPerSec: format.rate,
            nAvgBytesPerSec: format.rate * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: bytes * 8,
            cbSize: (size_of::<WAVEFORMATEXTENSIBLE>() - size_of::<WAVEFORMATEX>()) as u16,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: valid,
        },
        dwChannelMask: channel_mask(format.channels, mix),
        SubFormat: if format.layout == SampleLayout::F32 {
            KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        } else {
            KSDATAFORMAT_SUBTYPE_PCM
        },
    }
}

/// The format and channel mask a `WAVEFORMATEXTENSIBLE` describes.
///
/// # Safety
/// `data` points at `len` readable bytes.
unsafe fn parse(data: *const u8, len: usize) -> Option<(HwFormat, u32)> {
    if data.is_null() || len < size_of::<WAVEFORMATEXTENSIBLE>() {
        return None;
    }
    let w = unsafe { data.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
    let format = w.Format;
    if u32::from(format.wFormatTag) != WAVE_FORMAT_EXTENSIBLE || format.cbSize < 22 {
        return None;
    }
    let sub = w.SubFormat;
    let valid = unsafe { w.Samples.wValidBitsPerSample };
    let layout = match (format.wBitsPerSample, valid) {
        (32, _) if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT => SampleLayout::F32,
        _ if sub != KSDATAFORMAT_SUBTYPE_PCM => return None,
        (16, _) => SampleLayout::I16,
        (24, _) => SampleLayout::I24Packed,
        (32, 24) => SampleLayout::I24In32,
        (32, _) => SampleLayout::I32,
        _ => return None,
    };
    Some((
        HwFormat {
            rate: format.nSamplesPerSec,
            channels: format.nChannels,
            layout,
        },
        w.dwChannelMask,
    ))
}

/// The format set in the Sound control panel.
fn device_format(device: &IMMDevice) -> Option<(HwFormat, u32)> {
    property(device, &PKEY_AudioEngine_DeviceFormat, |value| unsafe {
        let v = &value.Anonymous.Anonymous;
        if v.vt != VT_BLOB {
            return None;
        }
        let blob = v.Anonymous.blob;
        parse(blob.pBlobData, blob.cbSize as usize)
    })
}

fn mix_format(client: &IAudioClient) -> Option<(HwFormat, u32)> {
    unsafe {
        let ptr = client.GetMixFormat().ok()?;
        let len =
            size_of::<WAVEFORMATEX>() + usize::from((&raw const (*ptr).cbSize).read_unaligned());
        let out = parse(ptr.cast(), len);
        CoTaskMemFree(Some(ptr.cast::<c_void>().cast_const()));
        out
    }
}

fn supported(client: &IAudioClient, wave: &WAVEFORMATEXTENSIBLE) -> bool {
    let ptr = std::ptr::from_ref(wave).cast::<WAVEFORMATEX>();
    unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, ptr, None) }.0 == 0
}

/// Event-driven exclusive mode wants the buffer and the period equal, and some
/// drivers then want both aligned to a whole number of their frames.
fn initialize(
    device: &IMMDevice,
    format: HwFormat,
    mix: Option<(u16, u32)>,
) -> Result<IAudioClient, HwError> {
    let wave = wave(format, mix);
    let ptr = std::ptr::from_ref(&wave).cast::<WAVEFORMATEX>();
    let client = activate(device)?;
    if !supported(&client, &wave) {
        return Err(HwError::Failed);
    }
    let mut period = 0i64;
    unsafe { client.GetDevicePeriod(Some(&mut period), None) }.map_err(hw_error)?;
    let init = |client: &IAudioClient, period: i64| unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            period,
            period,
            ptr,
            None,
        )
    };
    match init(&client, period) {
        Ok(()) => Ok(client),
        Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
            let frames = unsafe { client.GetBufferSize() }.map_err(hw_error)?;
            let aligned = (SECOND * f64::from(frames) / f64::from(format.rate) + 0.5) as i64;
            // A client can be initialized only once.
            let client = activate(device)?;
            init(&client, aligned).map_err(hw_error)?;
            Ok(client)
        }
        Err(e) => Err(hw_error(e)),
    }
}

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Playing {
    // The client goes before the event it signals.
    render: IAudioRenderClient,
    clock: IAudioClock,
    client: IAudioClient,
    event: Event,
    frequency: u64,
    frames: u32,
    format: HwFormat,
}

impl Playing {
    fn start(wanted: Option<&str>, format: HwFormat) -> Result<Playing, HwError> {
        let device = find(wanted)?;
        let mix = activate(&device)
            .ok()
            .and_then(|c| mix_format(&c))
            .map(|(f, mask)| (f.channels, mask));
        let client = initialize(&device, format, mix)?;
        unsafe {
            let event = Event(CreateEventW(None, false, false, None).map_err(hw_error)?);
            client.SetEventHandle(event.0).map_err(hw_error)?;
            let frames = client.GetBufferSize().map_err(hw_error)?;
            let render: IAudioRenderClient = client.GetService().map_err(hw_error)?;
            let clock: IAudioClock = client.GetService().map_err(hw_error)?;
            let frequency = clock.GetFrequency().map_err(hw_error)?;
            let silence = render.GetBuffer(frames).map_err(hw_error)?;
            let block = usize::from(format.channels) * format.layout.bytes();
            std::ptr::write_bytes(silence, 0, frames as usize * block);
            render.ReleaseBuffer(frames, 0).map_err(hw_error)?;
            client.Start().map_err(hw_error)?;
            Ok(Playing {
                render,
                clock,
                client,
                event,
                frequency: frequency.max(1),
                frames,
                format,
            })
        }
    }

    fn run(&self, source: &SharedSource, stop: &AtomicBool) {
        let channels = usize::from(self.format.channels);
        let samples = self.frames as usize * channels;
        let mut mix = vec![0.0f32; samples];
        let mut written = u64::from(self.frames);
        let mut missed = 0;
        let lost = || source.lock().unwrap_or_else(|e| e.into_inner()).lost();
        while !stop.load(Ordering::Acquire) {
            if unsafe { WaitForSingleObject(self.event.0, WAIT_MILLIS) } != WAIT_OBJECT_0 {
                missed += 1;
                if missed >= MAX_MISSED_EVENTS {
                    return lost();
                }
                continue;
            }
            missed = 0;
            if stop.load(Ordering::Acquire) {
                break;
            }
            let mut position = 0u64;
            let _ = unsafe { self.clock.GetPosition(&mut position, None) };
            let played = position as f64 / self.frequency as f64;
            let ahead = written as f64 / f64::from(self.format.rate) - played;
            let latency = Duration::from_secs_f64(ahead.clamp(0.0, 1.0));
            let Ok(buffer) = (unsafe { self.render.GetBuffer(self.frames) }) else {
                return lost();
            };
            match source.try_lock() {
                Ok(mut s) => s.render(&mut mix, latency),
                Err(_) => mix.fill(0.0),
            }
            // SAFETY: the buffer holds `frames` frames of the initialized format.
            let out = unsafe {
                std::slice::from_raw_parts_mut(buffer, samples * self.format.layout.bytes())
            };
            encode(&mix, self.format.layout, out);
            if unsafe { self.render.ReleaseBuffer(self.frames, 0) }.is_err() {
                return lost();
            }
            written += u64::from(self.frames);
        }
    }
}

impl Drop for Playing {
    fn drop(&mut self) {
        let _ = unsafe { self.client.Stop() };
    }
}

struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    _watch: Option<DefaultWatch>,
}

impl HwStream for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(super) struct Wasapi;

impl HwDriver for Wasapi {
    fn device(&self, wanted: Option<&str>) -> Result<HwDevice, HwError> {
        let _com = Com::new();
        let device = find(wanted)?;
        let client = activate(&device)?;
        let mix = mix_format(&client);
        let current = device_format(&device).or(mix).map(|(f, _)| f);
        let mask = mix.map(|(f, mask)| (f.channels, mask));
        let mut channels = vec![2u16];
        channels.extend(current.map(|c| c.channels));
        channels.extend(mask.map(|m| m.0));
        channels.sort_unstable();
        channels.dedup();
        let mut formats = Vec::new();
        for &channels in &channels {
            for rate in RATES {
                for layout in LAYOUTS {
                    let format = HwFormat {
                        rate,
                        channels,
                        layout,
                    };
                    if supported(&client, &wave(format, mask)) {
                        formats.push(format);
                    }
                }
            }
        }
        if let Some(name) = name(&device) {
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            if formats.is_empty() {
                formats = seen.get(&name).cloned().unwrap_or_default();
            } else {
                seen.insert(name, formats.clone());
            }
        }
        Ok(HwDevice { formats, current })
    }

    fn open(
        &self,
        wanted: Option<&str>,
        format: HwFormat,
        source: SharedSource,
    ) -> Result<Box<dyn HwStream>, HwError> {
        let watch = match wanted {
            None => watch_default(
                source
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .lost_handle(),
            ),
            Some(_) => None,
        };
        let wanted = wanted.map(str::to_owned);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let (ready, started) = mpsc::channel();
        let thread = thread::spawn(move || {
            let _com = Com::new();
            let playing = match Playing::start(wanted.as_deref(), format) {
                Ok(p) => p,
                Err(e) => {
                    drop(source);
                    let _ = ready.send(Err(e));
                    return;
                }
            };
            let _ = ready.send(Ok(()));
            let mut task = 0;
            let boost = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) };
            playing.run(&source, &stopped);
            if let Ok(handle) = boost {
                let _ = unsafe { AvRevertMmThreadCharacteristics(handle) };
            }
        });
        let mut stream = Stream {
            stop,
            thread: Some(thread),
            _watch: watch,
        };
        match started.recv() {
            Ok(Ok(())) => Ok(Box::new(stream)),
            failed => {
                if let Some(t) = stream.thread.take() {
                    let _ = t.join();
                }
                Err(failed.ok().and_then(Result::err).unwrap_or(HwError::Failed))
            }
        }
    }
}
