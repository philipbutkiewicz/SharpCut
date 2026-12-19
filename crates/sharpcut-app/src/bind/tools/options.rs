//! The transcode options panel.

use std::cell::RefCell;
use std::rc::Rc;

use sharpcut_engine::MessageKey;
use sharpcut_engine::export::planner::VideoParams;
use sharpcut_engine::session::UiCommand;
use sharpcut_engine::tools::builtin::{BuiltIn, Group, Tag, builtins};
use sharpcut_engine::tools::options::{
    codec_label, codecs_for, fit_to, has_profiles, preset_size, software_encoder,
};
use sharpcut_engine::tools::{ToolCommand, ToolEvent, TranscodeOptions};
use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, Crop, Deinterlace, DeinterlaceMethod, Denoise, DenoiseMethod,
    Detelecine, EncoderInfo, FieldOrder, Filters, HdrMode, RateControl, Rotate, Scaler, Sharpen,
    SharpenMethod, Speed, Strength, VideoCodec, interlaced_coding, native_quality,
};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel, Weak};

use super::inputs;
use crate::app::AppHandle;
use crate::message_text::message_text;
use crate::{GroupedRow, MainWindow, OptionsState};

const CONTAINERS: [Container; 8] = [
    Container::Mp4,
    Container::Mov,
    Container::Mkv,
    Container::WebM,
    Container::MpegTs,
    Container::MpegPs,
    Container::Avi,
    Container::Gif,
];
const SHORT_SIDES: [u32; 5] = [2160, 1440, 1080, 720, 480];
const CUSTOM: i32 = SHORT_SIDES.len() as i32 + 1;
const FRAME_RATES: [(i32, i32, &str); 9] = [
    (24000, 1001, "23.976"),
    (24, 1, "24"),
    (25, 1, "25"),
    (30000, 1001, "29.97"),
    (30, 1, "30"),
    (50, 1, "50"),
    (60000, 1001, "59.94"),
    (60, 1, "60"),
    (120, 1, "120"),
];
const BITRATES: [u32; 6] = [96, 128, 160, 192, 256, 320];
const CHANNELS: [u16; 3] = [1, 2, 6];
const SAMPLE_RATES: [u32; 2] = [44100, 48000];
const SCALERS: [Scaler; 3] = [Scaler::Bilinear, Scaler::Bicubic, Scaler::Lanczos];
/// The encoders' numbers, in the order listed.
const PRORES: [u8; 6] = [0, 1, 2, 3, 4, 5];
const DNXHR: [u8; 5] = [1, 2, 3, 4, 5];
const SPEEDS: [Speed; 3] = [Speed::Fast, Speed::Medium, Speed::Slow];

const STRENGTHS: [Strength; 3] = [Strength::Light, Strength::Medium, Strength::Strong];
const DEINTERLACERS: [DeinterlaceMethod; 4] = [
    DeinterlaceMethod::Bwdif,
    DeinterlaceMethod::Yadif,
    DeinterlaceMethod::W3fdif,
    DeinterlaceMethod::Estdif,
];
const DENOISERS: [DenoiseMethod; 2] = [DenoiseMethod::Hqdn3d, DenoiseMethod::Nlmeans];
const SHARPENERS: [SharpenMethod; 2] = [SharpenMethod::Unsharp, SharpenMethod::Cas];
const ROTATIONS: [Rotate; 4] = [
    Rotate::None,
    Rotate::Quarter,
    Rotate::Half,
    Rotate::ThreeQuarters,
];
const FIELD_ORDERS: [Option<FieldOrder>; 3] =
    [None, Some(FieldOrder::Top), Some(FieldOrder::Bottom)];

const DETELECINES: [Option<Detelecine>; 3] =
    [None, Some(Detelecine::Pullup), Some(Detelecine::FieldMatch)];

/// What the panel holds, including the values its hidden controls keep.
#[derive(Clone)]
struct Form {
    container: Container,
    codec: VideoCodec,
    encoder: Option<String>,
    size: i32,
    custom: (u32, u32),
    aspect_lock: bool,
    ratio: f64,
    fps: Option<Rational>,
    scaler: Scaler,
    speed: Speed,
    by_bitrate: bool,
    quality: u8,
    kbps: u32,
    two_pass: bool,
    audio_mode: i32,
    audio_codec: AudioCodec,
    audio_kbps: u32,
    channels: Option<u16>,
    sample_rate: Option<u32>,
    hdr: HdrMode,
    deinterlace: bool,
    filters: Filters,
    // Kept while their filter is off.
    denoise_strength: Strength,
    sharpen_strength: Strength,
    auto_deinterlace: bool,
    display: Option<(u32, u32)>,
    max_fps: Option<Rational>,
    profile: u8,
}

impl Default for Form {
    fn default() -> Self {
        let mut form = Form {
            container: Container::Mp4,
            codec: VideoCodec::H264,
            encoder: None,
            size: 0,
            custom: (1920, 1080),
            aspect_lock: true,
            ratio: 16.0 / 9.0,
            fps: None,
            scaler: Scaler::default(),
            speed: Speed::default(),
            by_bitrate: false,
            quality: 70,
            kbps: 8000,
            two_pass: false,
            audio_mode: 0,
            audio_codec: AudioCodec::Aac,
            audio_kbps: 192,
            channels: None,
            sample_rate: None,
            hdr: HdrMode::Keep,
            deinterlace: false,
            filters: Filters::default(),
            denoise_strength: Strength::Medium,
            sharpen_strength: Strength::Medium,
            auto_deinterlace: false,
            display: None,
            max_fps: None,
            profile: 3,
        };
        form.load(&TranscodeOptions::default());
        form
    }
}

fn even(v: f64) -> u32 {
    ((v / 2.0).round() as u32 * 2).max(2)
}

/// The picture as it is shown: square pixels, upright.
fn source_size() -> Option<(u32, u32)> {
    let v = source_video()?;
    let (num, den) = v.display.sar;
    let width = if num > 0 && den > 0 {
        even(f64::from(v.width) * f64::from(num) / f64::from(den))
    } else {
        v.width
    };
    let [a, b, _, d] = v.display.rotation;
    let turned = a == 0 && d == 0 && b != 0;
    let (w, h) = if turned {
        (v.height, width)
    } else {
        (width, v.height)
    };
    (w > 0 && h > 0).then_some((w, h))
}

fn source_video() -> Option<VideoParams> {
    SOURCE
        .with_borrow(Clone::clone)
        .or_else(|| inputs::infos().into_iter().find_map(|i| i.params.video))
}

/// The picture to size for when the input list is not in use, as in Export.
pub fn set_source(video: Option<VideoParams>) {
    if SOURCE.with_borrow(|s| *s == video) {
        return;
    }
    SOURCE.set(video);
    refresh("");
}

impl Form {
    fn size(&self) -> Option<(u32, u32)> {
        match self.size {
            0 => None,
            CUSTOM => Some(self.custom),
            i => Some(preset_size(SHORT_SIDES[i as usize - 1], self.shape())),
        }
    }

    /// The source as turned and cropped, or 16:9 while there is none.
    fn shape(&self) -> (u32, u32) {
        match source_size() {
            Some(size) => self.filters.shape(size),
            None if self.filters.quarter_turn() => (9, 16),
            None => (16, 9),
        }
    }

    fn has_interlace(&self) -> bool {
        interlaced_coding(
            self.encoder
                .as_deref()
                .unwrap_or_else(|| software_encoder(self.codec)),
        )
    }

    /// The engine's rule for the plain checkbox: fields when the rate has room.
    fn fields_room(&self) -> bool {
        let source = source_video().map(|v| v.frame_rate);
        self.fps.zip(source).is_some_and(|(fps, (num, den))| {
            f64::from(fps.num) / f64::from(fps.den) > num as f64 / den as f64 * 1.5
        })
    }

    /// The details of the deinterlacing that is on, or would be.
    fn deinterlacer(&self) -> Deinterlace {
        self.filters.deinterlace.unwrap_or_else(|| Deinterlace {
            bob: self.fields_room(),
            ..Deinterlace::default()
        })
    }

    /// The filters that run: interlacing only for encoders that code fields.
    fn active_filters(&self) -> Filters {
        let mut filters = self.filters.clone();
        if !self.has_interlace() {
            filters.interlace = None;
        }
        filters
    }

    /// How many settings of the Filters section are on.
    fn filters_count(&self) -> i32 {
        let f = self.active_filters();
        [
            f.detelecine.is_some(),
            f.deblock.is_some(),
            f.denoise.is_some(),
            f.chroma_smooth.is_some(),
            f.sharpen.is_some(),
            f.crop != Crop::default(),
            f.rotate != Rotate::None,
            f.hflip,
            f.vflip,
            f.grayscale,
            f.interlace.is_some(),
        ]
        .iter()
        .map(|&on| i32::from(on))
        .sum()
    }

    fn short_side(&self) -> Option<u32> {
        let preset = usize::try_from(self.size).ok()?.checked_sub(1)?;
        SHORT_SIDES.get(preset).copied()
    }

    fn options(&self) -> TranscodeOptions {
        TranscodeOptions {
            container: self.container,
            codec: self.codec,
            encoder: self.encoder.clone(),
            size: self.size(),
            short_side: self.short_side(),
            fps: self.fps,
            scaler: self.scaler,
            speed: self.speed,
            rate: if has_profiles(self.codec) {
                RateControl::Profile(self.profile)
            } else if self.by_bitrate {
                RateControl::Bitrate {
                    kbps: self.kbps,
                    two_pass: self.two_pass,
                }
            } else {
                RateControl::Quality(self.quality)
            },
            audio: match self.audio_mode {
                1 => AudioTarget::Encode {
                    codec: self.audio_codec,
                    kbps: self.audio_kbps,
                    channels: self.channels,
                    sample_rate: self.sample_rate,
                },
                2 => AudioTarget::Drop,
                _ => AudioTarget::Copy,
            },
            hdr: self.hdr,
            deinterlace: self.deinterlace,
            filters: self.active_filters(),
            auto_deinterlace: self.auto_deinterlace,
            display: self.display,
            max_fps: self.max_fps,
        }
    }

    fn load(&mut self, o: &TranscodeOptions) {
        // First: the size below depends on the turn and crop.
        self.filters = o.filters.clone();
        if let Some(d) = self.filters.denoise {
            self.denoise_strength = d.strength;
        }
        if let Some(s) = self.filters.sharpen {
            self.sharpen_strength = s.strength;
        }
        self.container = o.container;
        self.codec = o.codec;
        self.encoder = o.encoder.clone();
        // A raster with its own pixel shape is not one of the resolutions.
        let short = o.short_side.filter(|_| o.size.is_none());
        match o
            .size
            .or_else(|| short.map(|s| preset_size(s, self.shape())))
        {
            None => self.size = 0,
            Some(size) if o.display.is_some() => {
                self.size = CUSTOM;
                self.set_custom(size);
            }
            Some(size) => {
                let preset = SHORT_SIDES.iter().position(|&p| match o.short_side {
                    Some(short) => p == short,
                    None => preset_size(p, self.shape()) == size,
                });
                self.size = preset.map_or(CUSTOM, |i| i as i32 + 1);
                self.set_custom(size);
            }
        }
        self.fps = o.fps;
        self.scaler = o.scaler;
        self.speed = o.speed;
        match o.rate {
            RateControl::Profile(p) => self.profile = p,
            RateControl::Quality(q) => {
                self.by_bitrate = false;
                self.quality = q.min(100);
            }
            RateControl::Bitrate { kbps, two_pass } => {
                self.by_bitrate = true;
                self.kbps = kbps;
                self.two_pass = two_pass;
            }
        }
        match o.audio {
            AudioTarget::Copy => self.audio_mode = 0,
            AudioTarget::Drop => self.audio_mode = 2,
            AudioTarget::Encode {
                codec,
                kbps,
                channels,
                sample_rate,
            } => {
                self.audio_mode = 1;
                self.audio_codec = codec;
                self.audio_kbps = kbps;
                self.channels = channels;
                self.sample_rate = sample_rate;
            }
        }
        self.hdr = o.hdr;
        self.deinterlace = o.deinterlace;
        self.auto_deinterlace = o.auto_deinterlace;
        self.display = o.display;
        self.max_fps = o.max_fps;
    }

    fn set_custom(&mut self, size: (u32, u32)) {
        self.custom = size;
        if size.0 > 0 && size.1 > 0 {
            self.ratio = f64::from(size.0) / f64::from(size.1);
        }
    }
}

/// What the preset list shows as chosen.
#[derive(Clone, PartialEq, Eq)]
enum Pick {
    Own(String),
    BuiltIn(usize),
}

/// The choices, to put back after a dialog that borrows the panel.
pub struct Saved {
    form: Form,
    selected: Option<Pick>,
    codec_changed: bool,
    audio_changed: bool,
}

pub fn save() -> Saved {
    VIEW.with_borrow(|v| Saved {
        form: v.form.clone(),
        selected: v.selected.clone(),
        codec_changed: v.codec_changed,
        audio_changed: v.audio_changed,
    })
}

pub fn restore(saved: Saved) {
    VIEW.with_borrow_mut(|v| {
        v.form = saved.form;
        v.selected = saved.selected;
        v.codec_changed = saved.codec_changed;
        v.audio_changed = saved.audio_changed;
        v.drop_unsupported_two_pass();
    });
    refresh("");
}

type Listener = Rc<dyn Fn()>;

#[derive(Default)]
struct View {
    app: Option<AppHandle>,
    win: Weak<MainWindow>,
    form: Form,
    encoders: Option<Vec<EncoderInfo>>,
    tone_map: bool,
    presets: Vec<(String, TranscodeOptions)>,
    selected: Option<Pick>,
    codec_changed: bool,
    audio_changed: bool,
    builtins: Vec<BuiltIn>,
    // The options listeners last heard of.
    told: String,
    listeners: Vec<Listener>,
}

impl View {
    fn encoder(&self) -> Option<&EncoderInfo> {
        self.encoders
            .iter()
            .flatten()
            .filter(|e| e.codec == self.form.codec)
            .find(|e| match &self.form.encoder {
                Some(name) => e.name == *name,
                None => !e.hardware,
            })
    }

    fn drop_unsupported_two_pass(&mut self) {
        if self.encoder().is_some_and(|e| !e.two_pass) {
            self.form.two_pass = false;
        }
    }
}

thread_local! {
    static SOURCE: RefCell<Option<VideoParams>> = const { RefCell::new(None) };
    static VIEW: RefCell<View> = RefCell::new(View::default());
}

pub fn get() -> TranscodeOptions {
    let form = VIEW.with_borrow(|v| v.form.clone());
    form.options()
}

/// Sets every control, narrowed to what the container holds.
pub fn set(options: &TranscodeOptions) {
    let (fitted, _) = fit_to(options.container, options);
    let mut form = VIEW.with_borrow(|v| v.form.clone());
    form.load(&fitted);
    VIEW.with_borrow_mut(|v| {
        v.form = form;
        v.codec_changed = fitted.codec != options.codec;
        v.audio_changed = fitted.audio != options.audio;
        v.drop_unsupported_two_pass();
    });
    refresh("");
}

/// Called after the options changed.
pub fn on_change(f: impl Fn() + 'static) {
    VIEW.with_borrow_mut(|v| v.listeners.push(Rc::new(f)));
}

fn refresh(editing: &str) {
    render(editing);
    let now = format!("{:?}", get());
    let listeners = VIEW.with_borrow_mut(|v| {
        if v.told == now {
            return Vec::new();
        }
        v.told = now;
        v.listeners.clone()
    });
    for f in listeners {
        f();
    }
}

fn send(cmd: ToolCommand) {
    if let Some(app) = VIEW.with_borrow(|v| v.app.clone()) {
        app.send(UiCommand::Tools(cmd));
    }
}

fn window() -> Option<MainWindow> {
    VIEW.with_borrow(|v| v.win.upgrade())
}

fn pick<T: Copy>(list: &[T], index: i32) -> Option<T> {
    usize::try_from(index)
        .ok()
        .and_then(|i| list.get(i))
        .copied()
}

fn dimension(text: &str) -> Option<u32> {
    text.trim().parse().ok().filter(|v| (2..=16384).contains(v))
}

/// An empty field is no crop; anything else that is not a number is ignored.
fn set_crop(side: &mut u32, text: &str) {
    match text.trim() {
        "" => *side = 0,
        text => {
            if let Ok(pixels @ 0..=16384) = text.parse() {
                *side = pixels;
            }
        }
    }
}

/// Where `value` is among the choices after "Off".
fn level<T: PartialEq>(list: &[T], value: Option<T>) -> i32 {
    value
        .and_then(|v| list.iter().position(|x| *x == v))
        .map_or(0, |i| i as i32 + 1)
}

/// The control named `field` was edited: read it into the form.
fn edit(field: &str) {
    let Some(win) = window() else { return };
    let s = win.global::<OptionsState>();
    if field == "preset" {
        let picked = VIEW.with_borrow_mut(|v| {
            let index = usize::try_from(s.get_preset()).ok()?;
            let (name, options) = match v.presets.get(index) {
                Some((name, options)) => (name.clone(), options.clone()),
                None => {
                    let built = v.builtins.get(index - v.presets.len())?;
                    // Saving under a built-in's name is not replacing it.
                    (String::new(), built.options.clone())
                }
            };
            v.selected = Some(match v.presets.get(index) {
                Some(_) => Pick::Own(name.clone()),
                None => Pick::BuiltIn(index - v.presets.len()),
            });
            Some((name, options))
        });
        if let Some((name, options)) = picked {
            s.set_preset_name(name.into());
            set(&options);
        }
        return;
    }
    let mut form = VIEW.with_borrow(|v| v.form.clone());
    // Another size is shown with square pixels.
    if matches!(field, "size" | "width" | "height") {
        form.display = None;
    }
    match field {
        "container" => {
            let Some(container) = pick(&CONTAINERS, s.get_container()) else {
                return;
            };
            let old = form.options();
            let (new, _) = fit_to(container, &old);
            form.container = container;
            form.codec = new.codec;
            form.encoder = new.encoder;
            if let AudioTarget::Encode {
                codec,
                kbps,
                sample_rate,
                ..
            } = new.audio
            {
                form.audio_mode = 1;
                form.audio_codec = codec;
                form.audio_kbps = kbps;
                form.sample_rate = sample_rate;
            }
            match new.audio {
                AudioTarget::Drop => form.audio_mode = 2,
                _ => {
                    let codecs = codecs_for(container).1;
                    if !codecs.contains(&form.audio_codec) {
                        form.audio_codec = codecs.first().copied().unwrap_or(form.audio_codec);
                    }
                }
            }
            VIEW.with_borrow_mut(|v| {
                v.codec_changed = new.codec != old.codec;
                v.audio_changed = new.audio != old.audio;
            });
        }
        "codec" => {
            if let Some(codec) = pick(codecs_for(form.container).0, s.get_codec()) {
                form.codec = codec;
                form.encoder = None;
                VIEW.with_borrow_mut(|v| v.codec_changed = false);
            }
        }
        "encoder" => {
            let index = s.get_encoder();
            form.encoder = VIEW.with_borrow(|v| encoder_names(v).get(index as usize - 1).cloned());
        }
        "size" => {
            let before = form
                .size()
                .or_else(|| source_size().map(|s| form.filters.shape(s)));
            form.size = s.get_size();
            if form.size == CUSTOM {
                form.set_custom(before.unwrap_or(form.custom));
            }
        }
        "width" => {
            let w = dimension(&s.get_width_text());
            s.set_width_invalid(w.is_none());
            if let Some(w) = w {
                form.custom.0 = w;
                if form.aspect_lock {
                    form.custom.1 = even(f64::from(w) / form.ratio);
                }
            }
        }
        "height" => {
            let h = dimension(&s.get_height_text());
            s.set_height_invalid(h.is_none());
            if let Some(h) = h {
                form.custom.1 = h;
                if form.aspect_lock {
                    form.custom.0 = even(f64::from(h) * form.ratio);
                }
            }
        }
        "aspect" => {
            form.aspect_lock = s.get_aspect_lock();
            form.set_custom(form.custom);
        }
        "profile" => {
            let index = s.get_profile();
            let list = if form.codec == VideoCodec::ProRes {
                &PRORES[..]
            } else {
                &DNXHR[..]
            };
            form.profile = pick(list, index).unwrap_or(form.profile);
        }
        "frame-rate" => {
            form.max_fps = None;
            form.fps = match s.get_frame_rate() {
                0 => None,
                i => FRAME_RATES
                    .get(i as usize - 1)
                    .map(|&(n, d, _)| Rational::new(n, d))
                    .or(form.fps),
            };
        }
        "scaler" => form.scaler = pick(&SCALERS, s.get_scaler()).unwrap_or(form.scaler),
        "speed" => form.speed = pick(&SPEEDS, s.get_speed()).unwrap_or(form.speed),
        "rate-mode" => form.by_bitrate = s.get_rate_mode() == 1,
        "quality" => form.quality = s.get_quality().round().clamp(0.0, 100.0) as u8,
        "bitrate" => {
            let kbps = s.get_bitrate_text().trim().parse().ok().filter(|k| *k >= 1);
            s.set_bitrate_invalid(kbps.is_none());
            if let Some(kbps) = kbps {
                form.kbps = kbps;
            }
        }
        "two-pass" => form.two_pass = s.get_two_pass(),
        "audio-mode" => form.audio_mode = s.get_audio_mode(),
        "audio-codec" => {
            form.audio_codec =
                pick(codecs_for(form.container).1, s.get_audio_codec()).unwrap_or(form.audio_codec);
        }
        "audio-bitrate" => {
            form.audio_kbps = pick(&BITRATES, s.get_audio_bitrate()).unwrap_or(form.audio_kbps);
        }
        "channels" => {
            form.channels = match s.get_channel() {
                0 => None,
                i => pick(&CHANNELS, i - 1).or(form.channels),
            };
        }
        "sample-rate" => {
            form.sample_rate = match s.get_sample_rate() {
                0 => None,
                i => pick(&SAMPLE_RATES, i - 1).or(form.sample_rate),
            };
        }
        "tone-map" => {
            form.hdr = if s.get_tone_map() {
                HdrMode::ToneMap
            } else {
                HdrMode::Keep
            };
        }
        "deinterlace" => {
            form.deinterlace = s.get_deinterlace();
            if !form.deinterlace {
                form.filters.deinterlace = None;
            }
        }
        "deint-method" => {
            let mut d = form.deinterlacer();
            d.method = pick(&DEINTERLACERS, s.get_deint_method()).unwrap_or(d.method);
            form.filters.deinterlace = Some(d);
        }
        "deint-rate" => {
            let mut d = form.deinterlacer();
            d.bob = s.get_deint_rate() == 1;
            form.filters.deinterlace = Some(d);
        }
        "deint-which" => {
            let mut d = form.deinterlacer();
            d.flagged_only = s.get_deint_which() == 1;
            d.combed_only = s.get_deint_which() == 2;
            form.filters.deinterlace = Some(d);
        }
        "detelecine" => {
            form.filters.detelecine = pick(&DETELECINES, s.get_detelecine()).flatten();
        }
        "deblock" => form.filters.deblock = pick(&STRENGTHS, s.get_deblock() - 1),
        "chroma-smooth" => {
            form.filters.chroma_smooth = pick(&STRENGTHS, s.get_chroma_smooth() - 1);
        }
        "denoise" | "denoise-strength" => {
            form.denoise_strength =
                pick(&STRENGTHS, s.get_denoise_strength()).unwrap_or(form.denoise_strength);
            form.filters.denoise = pick(&DENOISERS, s.get_denoise() - 1).map(|method| Denoise {
                method,
                strength: form.denoise_strength,
            });
        }
        "sharpen" | "sharpen-strength" => {
            form.sharpen_strength =
                pick(&STRENGTHS, s.get_sharpen_strength()).unwrap_or(form.sharpen_strength);
            form.filters.sharpen = pick(&SHARPENERS, s.get_sharpen() - 1).map(|method| Sharpen {
                method,
                strength: form.sharpen_strength,
            });
        }
        "crop-left" => set_crop(&mut form.filters.crop.left, &s.get_crop_left_text()),
        "crop-right" => set_crop(&mut form.filters.crop.right, &s.get_crop_right_text()),
        "crop-top" => set_crop(&mut form.filters.crop.top, &s.get_crop_top_text()),
        "crop-bottom" => set_crop(&mut form.filters.crop.bottom, &s.get_crop_bottom_text()),
        "rotate" => {
            form.filters.rotate = pick(&ROTATIONS, s.get_rotate()).unwrap_or_default();
        }
        "hflip" => form.filters.hflip = s.get_hflip(),
        "vflip" => form.filters.vflip = s.get_vflip(),
        "grayscale" => form.filters.grayscale = s.get_grayscale(),
        "interlace" => {
            form.filters.interlace = pick(&FIELD_ORDERS, s.get_interlace()).flatten();
        }
        "auto-deinterlace" => form.auto_deinterlace = s.get_auto_deinterlace(),
        _ => return,
    }
    VIEW.with_borrow_mut(|v| {
        v.form = form;
        v.selected = None;
        if field.starts_with("audio") {
            v.audio_changed = false;
        }
        v.drop_unsupported_two_pass();
    });
    refresh(field);
}

fn encoder_names(v: &View) -> Vec<String> {
    let mut names: Vec<String> = v
        .encoders
        .iter()
        .flatten()
        .filter(|e| e.codec == v.form.codec)
        .map(|e| e.name.clone())
        .collect();
    // A preset may name an encoder this machine lacks: keep it in sight.
    if let Some(name) = &v.form.encoder
        && !names.contains(name)
    {
        names.push(name.clone());
    }
    names
}

fn model(items: Vec<SharedString>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items))
}

fn update(
    current: ModelRc<SharedString>,
    new: Vec<SharedString>,
    set: impl FnOnce(ModelRc<SharedString>),
) {
    if !current.iter().eq(new.iter().cloned()) {
        set(model(new));
    }
}

/// `list` as labels, with `value` appended when it is not in it, and its index.
fn numbers<T: Copy + PartialEq + std::fmt::Display>(
    list: &[T],
    value: T,
    unit: &str,
) -> (Vec<SharedString>, i32) {
    let mut all = list.to_vec();
    if !all.contains(&value) {
        all.push(value);
    }
    let index = all.iter().position(|v| *v == value).unwrap_or(0);
    let labels = all.iter().map(|v| format!("{v}{unit}").into()).collect();
    (labels, index as i32)
}

fn audio_name(codec: AudioCodec) -> &'static str {
    match codec {
        AudioCodec::Aac => "AAC",
        AudioCodec::Opus => "Opus",
        AudioCodec::Mp3 => "MP3",
        AudioCodec::Ac3 => "AC-3",
        AudioCodec::Flac => "FLAC",
        AudioCodec::Eac3 => "E-AC-3",
        AudioCodec::Mp2 => "MP2",
        AudioCodec::Alac => "ALAC",
        AudioCodec::Vorbis => "Vorbis",
        AudioCodec::Pcm => "PCM",
    }
}

/// The user's presets, then the built-in ones, and the list's height.
fn preset_rows(s: &OptionsState, v: &View) -> (Vec<GroupedRow>, f32) {
    let own = v.presets.iter().map(|p| (0, SharedString::from(&p.0)));
    let built = v.builtins.iter().map(|b| {
        let group = match b.group {
            Group::Everyday => 1,
            Group::Large => 2,
            Group::Gameplay => 3,
            Group::Recordings => 4,
            Group::Smaller => 5,
            Group::Archive => 6,
            Group::Web => 7,
            Group::Editing => 8,
            Group::Gif => 9,
            Group::DvdSize => 10,
            Group::Dvd => 11,
        };
        let name = SharedString::from(&b.name);
        let text = match b.tag {
            Tag::None => name,
            Tag::Recommended => s.invoke_recommended(name),
            Tag::SourceSize => s.invoke_source_size(name),
        };
        (group, text)
    });
    let mut rows = Vec::new();
    let (mut last, mut y) = (None, 0.0);
    for (group, text) in own.chain(built) {
        let heading = if last == Some(group) {
            SharedString::new()
        } else {
            y += 25.0;
            s.invoke_heading(group)
        };
        last = Some(group);
        rows.push(GroupedRow {
            text,
            heading,
            top: y,
        });
        y += 29.0;
    }
    (rows, (y - 1.0f32).max(0.0))
}

fn render(editing: &str) {
    let Some(win) = window() else { return };
    let s = win.global::<OptionsState>();
    VIEW.with_borrow(|v| {
        let f = &v.form;
        let (video, audio) = codecs_for(f.container);

        let (rows, height) = preset_rows(&s, v);
        if !s.get_presets().iter().eq(rows.iter().cloned()) {
            s.set_presets(ModelRc::new(VecModel::from(rows)));
        }
        s.set_presets_height(height);
        s.set_own_presets(v.presets.len() as i32);
        let preset = match &v.selected {
            Some(Pick::Own(name)) => v.presets.iter().position(|p| p.0 == *name),
            Some(Pick::BuiltIn(i)) => Some(v.presets.len() + i),
            None => None,
        };
        s.set_preset(preset.map_or(-1, |i| i as i32));

        s.set_container(
            CONTAINERS
                .iter()
                .position(|c| *c == f.container)
                .unwrap_or(0) as i32,
        );
        update(
            s.get_codecs(),
            video.iter().map(|&c| codec_label(c).into()).collect(),
            |m| s.set_codecs(m),
        );
        s.set_codec(video.iter().position(|c| *c == f.codec).unwrap_or(0) as i32);
        s.set_codec_changed(v.codec_changed);

        let names = encoder_names(v);
        let mut labels = vec![s.invoke_automatic()];
        labels.extend(names.iter().map(|name| {
            let known = v.encoders.iter().flatten().find(|e| e.name == *name);
            match known {
                Some(e) if e.hardware => s.invoke_hardware(name.into()),
                Some(_) => s.invoke_software(name.into()),
                None => name.into(),
            }
        }));
        update(s.get_encoders(), labels, |m| s.set_encoders(m));
        let chosen = f
            .encoder
            .as_ref()
            .and_then(|e| names.iter().position(|n| n == e));
        s.set_encoder(chosen.map_or(0, |i| i as i32 + 1));
        let missing = v.encoders.is_some() && v.encoder().is_none();
        s.set_encoder_missing(if missing {
            message_text(&MessageKey::ToolNoEncoder {
                codec: codec_label(f.codec).into(),
            })
        } else {
            SharedString::new()
        });

        s.set_size(f.size);
        if editing != "width" {
            s.set_width_text(f.custom.0.to_string().into());
            s.set_width_invalid(false);
        }
        if editing != "height" {
            s.set_height_text(f.custom.1.to_string().into());
            s.set_height_invalid(false);
        }
        s.set_aspect_lock(f.aspect_lock);

        let mut rates = vec![match f.max_fps {
            Some(max) => s.invoke_at_most(max.num / max.den.max(1)),
            None => s.invoke_source(),
        }];
        rates.extend(FRAME_RATES.iter().map(|r| SharedString::from(r.2)));
        let rate = match f.fps {
            None => 0,
            Some(fps) => FRAME_RATES
                .iter()
                .position(|&(n, d, _)| {
                    i64::from(n) * i64::from(fps.den) == i64::from(fps.num) * i64::from(d)
                })
                .map_or_else(
                    || {
                        rates.push(format!("{}/{}", fps.num, fps.den).into());
                        rates.len() as i32 - 1
                    },
                    |i| i as i32 + 1,
                ),
        };
        update(s.get_frame_rates(), rates, |m| s.set_frame_rates(m));
        s.set_frame_rate(rate);
        s.set_scaler(SCALERS.iter().position(|x| *x == f.scaler).unwrap_or(1) as i32);
        s.set_speed(SPEEDS.iter().position(|x| *x == f.speed).unwrap_or(1) as i32);

        let profiles: &[&str] = match f.codec {
            VideoCodec::ProRes => &["Proxy", "LT", "422", "422 HQ", "4444", "4444 XQ"],
            VideoCodec::DnxHr => &["LB", "SQ", "HQ", "HQX", "444"],
            _ => &[],
        };
        update(
            s.get_profiles(),
            profiles.iter().map(|&p| p.into()).collect(),
            |m| s.set_profiles(m),
        );
        let list = if f.codec == VideoCodec::ProRes {
            &PRORES[..]
        } else {
            &DNXHR[..]
        };
        s.set_profile(list.iter().position(|p| *p == f.profile).unwrap_or(0) as i32);
        s.set_has_rate(!matches!(
            f.codec,
            VideoCodec::ProRes | VideoCodec::DnxHr | VideoCodec::Ffv1 | VideoCodec::Gif
        ));
        s.set_has_speed(matches!(
            f.codec,
            VideoCodec::H264 | VideoCodec::Hevc | VideoCodec::Av1 | VideoCodec::Vp9
        ));
        s.set_has_audio(!audio.is_empty());

        s.set_rate_mode(i32::from(f.by_bitrate));
        s.set_quality(f.quality.into());
        let q = f.quality;
        s.set_quality_text(q.to_string().into());
        s.set_quality_detail(match v.encoder() {
            Some(e) => format!("{}: {}", e.name, native_quality(&e.name, q)).into(),
            None => SharedString::new(),
        });
        if editing != "bitrate" {
            s.set_bitrate_text(f.kbps.to_string().into());
            s.set_bitrate_invalid(false);
        }
        s.set_two_pass(f.two_pass);
        s.set_two_pass_supported(v.encoder().is_some_and(|e| e.two_pass));

        s.set_audio_mode(f.audio_mode);
        update(
            s.get_audio_codecs(),
            audio.iter().map(|&c| audio_name(c).into()).collect(),
            |m| s.set_audio_codecs(m),
        );
        let index = audio.iter().position(|c| *c == f.audio_codec).unwrap_or(0);
        s.set_audio_codec(index as i32);
        s.set_audio_changed(v.audio_changed);
        s.set_audio_lossless(matches!(
            f.audio_codec,
            AudioCodec::Flac | AudioCodec::Alac | AudioCodec::Pcm
        ));
        let (labels, index) = numbers(&BITRATES, f.audio_kbps, " kbit/s");
        update(s.get_audio_bitrates(), labels, |m| s.set_audio_bitrates(m));
        s.set_audio_bitrate(index);
        for (list, value, unit, is_rate) in [
            (
                &CHANNELS.map(u32::from)[..],
                f.channels.map(u32::from),
                "",
                false,
            ),
            (&SAMPLE_RATES[..], f.sample_rate, " Hz", true),
        ] {
            let (mut labels, index) = match value {
                Some(value) => {
                    let (labels, i) = numbers(list, value, unit);
                    (labels, i + 1)
                }
                None => (
                    list.iter().map(|v| format!("{v}{unit}").into()).collect(),
                    0,
                ),
            };
            labels.insert(0, s.invoke_source());
            if is_rate {
                update(s.get_sample_rates(), labels, |m| s.set_sample_rates(m));
                s.set_sample_rate(index);
            } else {
                update(s.get_channels(), labels, |m| s.set_channels(m));
                s.set_channel(index);
            }
        }

        s.set_tone_map(f.hdr == HdrMode::ToneMap);
        s.set_tone_map_available(v.tone_map);
        s.set_deinterlace(f.deinterlace || f.filters.deinterlace.is_some());
        s.set_auto_deinterlace(f.auto_deinterlace);
        render_filters(&s, f, editing);
    });
    let hdr = SOURCE.with_borrow(|s| match s {
        Some(v) => v.hdr,
        None => inputs::infos()
            .iter()
            .any(|i| i.params.video.as_ref().is_some_and(|v| v.hdr)),
    });
    s.set_has_hdr(hdr);
}

fn render_filters(s: &OptionsState, f: &Form, editing: &str) {
    let x = &f.filters;
    s.set_filters_count(f.filters_count());
    let d = f.deinterlacer();
    let method = DEINTERLACERS.iter().position(|m| *m == d.method);
    s.set_deint_method(method.unwrap_or(0) as i32);
    s.set_deint_rate(i32::from(d.bob));
    s.set_deint_which(if d.combed_only {
        2
    } else {
        i32::from(d.flagged_only)
    });
    let detelecine = DETELECINES.iter().position(|c| *c == x.detelecine);
    s.set_detelecine(detelecine.unwrap_or(0) as i32);
    s.set_deblock(level(&STRENGTHS, x.deblock));
    s.set_chroma_smooth(level(&STRENGTHS, x.chroma_smooth));
    s.set_denoise(level(&DENOISERS, x.denoise.map(|d| d.method)));
    s.set_denoise_strength(level(&STRENGTHS, Some(f.denoise_strength)) - 1);
    s.set_sharpen(level(&SHARPENERS, x.sharpen.map(|p| p.method)));
    s.set_sharpen_strength(level(&STRENGTHS, Some(f.sharpen_strength)) - 1);
    if editing != "crop-left" {
        s.set_crop_left_text(x.crop.left.to_string().into());
    }
    if editing != "crop-right" {
        s.set_crop_right_text(x.crop.right.to_string().into());
    }
    if editing != "crop-top" {
        s.set_crop_top_text(x.crop.top.to_string().into());
    }
    if editing != "crop-bottom" {
        s.set_crop_bottom_text(x.crop.bottom.to_string().into());
    }
    let rotate = ROTATIONS.iter().position(|r| *r == x.rotate);
    s.set_rotate(rotate.unwrap_or(0) as i32);
    s.set_hflip(x.hflip);
    s.set_vflip(x.vflip);
    s.set_grayscale(x.grayscale);
    s.set_has_interlace(f.has_interlace());
    let order = FIELD_ORDERS.iter().position(|o| *o == x.interlace);
    s.set_interlace(order.unwrap_or(0) as i32);
}

pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb >= 1000.0 {
        format!("{:.1} GB", mb / 1000.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

pub fn bind(win: &MainWindow, app: &AppHandle) {
    VIEW.with_borrow_mut(|v| {
        v.app = Some(app.clone());
        v.win = win.as_weak();
        v.builtins = builtins();
    });
    let s = win.global::<OptionsState>();
    s.on_changed(|field| {
        if let Some(win) = window() {
            crate::bind::mark_edited(&win);
        }
        edit(&field);
    });
    s.on_save_preset(|| {
        let Some(win) = window() else { return };
        let name = win.global::<OptionsState>().get_preset_name();
        let name = name.trim();
        if !name.is_empty() {
            VIEW.with_borrow_mut(|v| v.selected = Some(Pick::Own(name.to_string())));
            send(ToolCommand::SavePreset(name.to_string(), get()));
        }
    });
    s.on_delete_preset(|| {
        let Some(win) = window() else { return };
        let index = win.global::<OptionsState>().get_preset();
        let name = VIEW.with_borrow(|v| v.presets.get(index as usize).map(|p| p.0.clone()));
        if let Some(name) = name {
            send(ToolCommand::DeletePreset(name));
        }
    });
    inputs::on_change(|| refresh(""));
    render("");
    VIEW.with_borrow_mut(|v| v.told = format!("{:?}", v.form.options()));
}

pub fn on_event(win: &MainWindow, event: &ToolEvent) {
    match event {
        ToolEvent::Encoders { list, tone_map } => {
            VIEW.with_borrow_mut(|v| {
                v.encoders = Some(list.clone());
                v.tone_map = *tone_map;
                v.drop_unsupported_two_pass();
            });
            refresh("");
        }
        ToolEvent::Presets(presets) => {
            VIEW.with_borrow_mut(|v| v.presets = presets.clone());
            render("");
        }
        ToolEvent::Preview(preview) => {
            let text = match preview.est_bytes {
                0 => String::new(),
                n if preview.rough => format!("~{}", size_text(n)),
                n => size_text(n),
            };
            win.global::<OptionsState>().set_estimate(text.into());
        }
        _ => {}
    }
}
