//! `--export`: the Export dialog's choices as flags. What is not given stays as saved.

use std::path::PathBuf;

use sharpcut_engine::export::types::{
    Consent, ExportMode, ExportRequest, OnExists, OutputLocation, StreamAction, StreamKey,
};
use sharpcut_engine::settings::{AfterMode, ExportSettings};
use sharpcut_engine::tools::builtin::builtins;
use sharpcut_engine::tools::options::{TranscodeOptions, fit_to};
use sharpcut_engine::tools::presets::Presets;
use sharpcut_engine::{ClipId, SegmentId};
use sharpcut_media::Rational;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::transcode::{
    AudioCodec, AudioTarget, Deinterlace, DeinterlaceMethod, Denoise, DenoiseMethod, Detelecine,
    FieldOrder, Filters, HdrMode, RateControl, Rotate, Scaler, Sharpen, SharpenMethod, Speed,
    Strength, VideoCodec,
};

pub const USAGE: &str = "\
sharpcut-app --export PROJECT.sharpcut [options] [OUTPUT_FOLDER]

Anything not given is taken from the saved Export settings.

  --mode separate|merge        --cut keyframe|exact      --snap nearest|before|after
  --container source|mp4|mov|mkv|webm|ts|m2ts|mpg|avi|flv|wmv|ogv|gif
  --chapters | --no-chapters   --name TEMPLATE           --segments 1,3
  --out DIR | --next-to-source | --working-folder
  --existing number|overwrite  --log | --no-log
  --boundary reencode|keyframe   what an exact cut may do where it cannot copy
  --drop-stream INDEX            leave out a stream (repeatable)
  --after keep|list|delete       delete needs --yes
  --list-presets

Re-encoding (any of these turns it on):
  --reencode                   --preset NAME
  --codec h264|hevc|av1|vp9|mpeg2|prores|dnxhr|mpeg4|mjpeg|ffv1|gif
  --encoder NAME               --speed fast|medium|slow
  --quality 0..100 | --bitrate KBPS [--two-pass] | --profile N
  --size WxH | --height N      --display WxH             --scaler bilinear|bicubic|lanczos
  --fps N[/D]                  --max-fps N[/D]
  --audio copy|none|aac|opus|mp3|ac3|eac3|flac|mp2|alac|vorbis|pcm
  --audio-bitrate KBPS         --channels N              --sample-rate HZ
  --hdr keep|sdr               --deinterlace             --auto-deinterlace
  --detelecine pullup|fieldmatch
  --deinterlace-filter yadif|bwdif|w3fdif|estdif [--bob] [--combed-only] [--flagged-only]
  --deblock light|medium|strong            --chroma-smooth light|medium|strong
  --denoise hqdn3d|nlmeans[:STRENGTH]      --sharpen unsharp|cas[:STRENGTH]
  --crop LEFT:RIGHT:TOP:BOTTOM             --rotate 90|180|270
  --hflip  --vflip  --grayscale            --interlace top|bottom
";

#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Saved,
    Folder(PathBuf),
    NextToSource,
    WorkingFolder,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub mode: Option<ExportMode>,
    cut: Option<CutMode>,
    snap: Option<SnapMode>,
    /// `Some(None)` is the source's own.
    container: Option<Option<Container>>,
    chapters: Option<bool>,
    name: Option<String>,
    pub place: Place,
    existing: Option<OnExists>,
    log: Option<bool>,
    boundary: Option<Consent>,
    /// 1-based, as the segment list numbers them.
    segments: Vec<usize>,
    drop_streams: Vec<usize>,
    pub after: AfterMode,
    yes: bool,
    preset: Option<String>,
    /// Applied over the preset, in the order given.
    reencode: Vec<(String, String)>,
    reencodes: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: None,
            cut: None,
            snap: None,
            container: None,
            chapters: None,
            name: None,
            place: Place::Saved,
            existing: None,
            log: None,
            boundary: None,
            segments: Vec::new(),
            drop_streams: Vec::new(),
            after: AfterMode::Keep,
            yes: false,
            preset: None,
            reencode: Vec::new(),
            reencodes: false,
        }
    }
}

const VALUED: [&str; 22] = [
    "--codec",
    "--encoder",
    "--speed",
    "--quality",
    "--bitrate",
    "--profile",
    "--size",
    "--height",
    "--display",
    "--scaler",
    "--fps",
    "--max-fps",
    "--audio",
    "--audio-bitrate",
    "--channels",
    "--sample-rate",
    "--hdr",
    "--detelecine",
    "--deinterlace-filter",
    "--deblock",
    "--chroma-smooth",
    "--denoise",
];
const VALUED_MORE: [&str; 4] = ["--sharpen", "--crop", "--rotate", "--interlace"];
const SWITCHES: [&str; 9] = [
    "--two-pass",
    "--deinterlace",
    "--auto-deinterlace",
    "--bob",
    "--combed-only",
    "--flagged-only",
    "--hflip",
    "--vflip",
    "--grayscale",
];

fn pick<T: Clone>(flag: &str, value: &str, from: &[(&str, T)]) -> Result<T, String> {
    from.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(value))
        .map(|(_, v)| v.clone())
        .ok_or_else(|| {
            let names: Vec<&str> = from.iter().map(|(n, _)| *n).collect();
            format!("{flag} takes {}, not {value}", names.join("|"))
        })
}

fn number<T: std::str::FromStr>(flag: &str, value: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("{flag} takes a number, not {value}"))
}

fn containers() -> Vec<(&'static str, Container)> {
    use Container as C;
    [
        C::Mp4,
        C::Mov,
        C::Mkv,
        C::WebM,
        C::MpegTs,
        C::M2ts,
        C::MpegPs,
        C::Avi,
        C::Flv,
        C::Asf,
        C::Ogg,
        C::Gif,
    ]
    .into_iter()
    .map(|c| (c.ext(), c))
    .collect()
}

impl Options {
    /// Takes the flag if it is one of these; `next` gives its value.
    pub fn take(
        &mut self,
        flag: &str,
        next: &mut dyn FnMut() -> Option<String>,
    ) -> Result<bool, String> {
        let mut value = || next().ok_or_else(|| format!("{flag} needs a value"));
        match flag {
            "--mode" => {
                let from = [
                    ("separate", ExportMode::Separate),
                    ("merge", ExportMode::Merge),
                ];
                self.mode = Some(pick(flag, &value()?, &from)?);
            }
            "--cut" => {
                let from = [("keyframe", CutMode::Keyframe), ("exact", CutMode::Exact)];
                self.cut = Some(pick(flag, &value()?, &from)?);
            }
            "--snap" => {
                let from = [
                    ("nearest", SnapMode::Nearest),
                    ("before", SnapMode::Before),
                    ("after", SnapMode::After),
                ];
                self.snap = Some(pick(flag, &value()?, &from)?);
            }
            "--container" => {
                let mut from: Vec<(&str, Option<Container>)> = vec![("source", None)];
                from.extend(containers().into_iter().map(|(n, c)| (n, Some(c))));
                self.container = Some(pick(flag, &value()?, &from)?);
            }
            "--chapters" => self.chapters = Some(true),
            "--no-chapters" => self.chapters = Some(false),
            "--name" => self.name = Some(value()?),
            "--out" => self.place = Place::Folder(value()?.into()),
            "--next-to-source" => self.place = Place::NextToSource,
            "--working-folder" => self.place = Place::WorkingFolder,
            "--existing" => {
                let from = [
                    ("number", OnExists::AutoNumber),
                    ("overwrite", OnExists::Overwrite),
                ];
                self.existing = Some(pick(flag, &value()?, &from)?);
            }
            "--log" => self.log = Some(true),
            "--no-log" => self.log = Some(false),
            "--boundary" => {
                let from = [
                    ("reencode", Consent::Reencode),
                    ("keyframe", Consent::UseKeyframe),
                ];
                self.boundary = Some(pick(flag, &value()?, &from)?);
            }
            "--segments" => {
                for part in value()?.split(',') {
                    self.segments.push(number(flag, part.trim())?);
                }
            }
            "--drop-stream" => self.drop_streams.push(number(flag, &value()?)?),
            "--after" => {
                let from = [
                    ("keep", AfterMode::Keep),
                    ("list", AfterMode::SaveList),
                    ("delete", AfterMode::Delete),
                ];
                self.after = pick(flag, &value()?, &from)?;
            }
            "--yes" => self.yes = true,
            "--reencode" => self.reencodes = true,
            "--preset" => {
                self.preset = Some(value()?);
                self.reencodes = true;
            }
            _ if SWITCHES.contains(&flag) => {
                self.reencode.push((flag.into(), String::new()));
                self.reencodes = true;
            }
            _ if VALUED.contains(&flag) || VALUED_MORE.contains(&flag) => {
                let v = value()?;
                // Checked now, so a typing mistake fails before anything is opened.
                change(&mut TranscodeOptions::default(), flag, &v)?;
                self.reencode.push((flag.into(), v));
                self.reencodes = true;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.after == AfterMode::Delete && !self.yes {
            return Err("--after delete removes the source files; add --yes".into());
        }
        Ok(())
    }

    /// `segments` in list order; `clips` of the project; `presets` from the config folder.
    pub fn apply(
        &self,
        request: &mut ExportRequest,
        saved: &ExportSettings,
        segments: &[SegmentId],
        clips: &[ClipId],
        presets: &std::path::Path,
    ) -> Result<(), String> {
        if let Some(cut) = self.cut {
            request.cut_mode = cut;
        }
        if let Some(snap) = self.snap {
            request.snap = snap;
        }
        if let Some(container) = self.container {
            request.same_as_source = container.is_none();
            if let Some(c) = container {
                request.container = c;
            }
        }
        let merge = request.mode == ExportMode::Merge;
        let chapters = self.chapters.unwrap_or(if merge {
            saved.chapters_merge
        } else {
            saved.chapters_separate
        });
        if let Some(name) = &self.name {
            request.template = name.clone();
        }
        match self.place {
            Place::Saved | Place::Folder(_) => {}
            Place::NextToSource => request.location = OutputLocation::NextToSource,
            Place::WorkingFolder => request.location = OutputLocation::WorkingFolder,
        }
        if let Some(existing) = self.existing {
            request.on_exists = existing;
        }
        if let Some(log) = self.log {
            request.write_log = log;
        }
        request.after = self.after;
        if let Some(consent) = self.boundary {
            request.consent = segments.iter().map(|&id| (id, consent)).collect();
        }
        if !self.segments.is_empty() {
            let chosen: Result<Vec<SegmentId>, String> = self
                .segments
                .iter()
                .map(|&n| {
                    n.checked_sub(1)
                        .and_then(|i| segments.get(i).copied())
                        .ok_or_else(|| format!("there is no segment {n}"))
                })
                .collect();
            request.segments = Some(chosen?);
        }
        for &clip in clips {
            for &index in &self.drop_streams {
                request
                    .streams
                    .insert(StreamKey { clip, index }, StreamAction::Drop);
            }
        }
        if self.reencodes {
            let mut options = match &self.preset {
                Some(name) => preset(name, presets)?,
                None => TranscodeOptions::default(),
            };
            for (flag, value) in &self.reencode {
                change(&mut options, flag, value)?;
            }
            // As in the dialog, the panel has its own container.
            if let Some(Some(c)) = self.container {
                options.container = c;
            }
            options = fit_to(options.container, &options).0;
            request.container = options.container;
            request.same_as_source = false;
            request.reencode = Some(options);
        }
        request.chapters = chapters && request.container.supports_chapters();
        Ok(())
    }
}

pub fn preset_names(dir: &std::path::Path) -> Vec<String> {
    builtins()
        .into_iter()
        .map(|b| b.name)
        .chain(Presets::load(dir).into_iter().map(|p| p.0))
        .collect()
}

/// A saved preset wins over a built-in one of the same name.
fn preset(name: &str, dir: &std::path::Path) -> Result<TranscodeOptions, String> {
    Presets::load(dir)
        .into_iter()
        .chain(builtins().into_iter().map(|b| (b.name, b.options)))
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, o)| o)
        .ok_or_else(|| format!("there is no preset {name}; see --list-presets"))
}

fn pair(flag: &str, value: &str) -> Result<(u32, u32), String> {
    let (w, h) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("{flag} takes WIDTHxHEIGHT, not {value}"))?;
    Ok((number(flag, w)?, number(flag, h)?))
}

fn rate(flag: &str, value: &str) -> Result<Rational, String> {
    let (n, d) = value.split_once('/').unwrap_or((value, "1"));
    let (n, d): (i32, i32) = (number(flag, n)?, number(flag, d)?);
    if n <= 0 || d <= 0 {
        return Err(format!("{flag} must be above zero"));
    }
    Ok(Rational::new(n, d))
}

fn strength(flag: &str, value: &str) -> Result<Strength, String> {
    let from = [
        ("light", Strength::Light),
        ("medium", Strength::Medium),
        ("strong", Strength::Strong),
    ];
    pick(flag, value, &from)
}

/// `method` or `method:strength`.
fn with_strength<'a>(flag: &str, value: &'a str) -> Result<(&'a str, Strength), String> {
    match value.split_once(':') {
        Some((method, s)) => Ok((method, strength(flag, s)?)),
        None => Ok((value, Strength::default())),
    }
}

fn deinterlace(filters: &mut Filters) -> &mut Deinterlace {
    filters.deinterlace.get_or_insert_with(Deinterlace::default)
}

/// One field of the audio encode, turning a copy into AAC first.
fn audio(o: &mut TranscodeOptions, set: impl FnOnce(&mut u32, &mut Option<u16>, &mut Option<u32>)) {
    if !matches!(o.audio, AudioTarget::Encode { .. }) {
        o.audio = encode(AudioCodec::Aac);
    }
    if let AudioTarget::Encode {
        kbps,
        channels,
        sample_rate,
        ..
    } = &mut o.audio
    {
        set(kbps, channels, sample_rate);
    }
}

fn encode(codec: AudioCodec) -> AudioTarget {
    AudioTarget::Encode {
        codec,
        kbps: 192,
        channels: None,
        sample_rate: None,
    }
}

fn change(o: &mut TranscodeOptions, flag: &str, v: &str) -> Result<(), String> {
    match flag {
        "--codec" => {
            use VideoCodec as V;
            let from = [
                ("h264", V::H264),
                ("hevc", V::Hevc),
                ("av1", V::Av1),
                ("vp9", V::Vp9),
                ("mpeg2", V::Mpeg2),
                ("prores", V::ProRes),
                ("dnxhr", V::DnxHr),
                ("mpeg4", V::Mpeg4),
                ("mjpeg", V::Mjpeg),
                ("ffv1", V::Ffv1),
                ("gif", V::Gif),
            ];
            o.codec = pick(flag, v, &from)?;
            o.encoder = None;
            if o.codec == V::Gif {
                o.container = Container::Gif;
            }
        }
        "--encoder" => o.encoder = Some(v.into()),
        "--speed" => {
            let from = [
                ("fast", Speed::Fast),
                ("medium", Speed::Medium),
                ("slow", Speed::Slow),
            ];
            o.speed = pick(flag, v, &from)?;
        }
        "--quality" => {
            let q: u8 = number(flag, v)?;
            o.rate = RateControl::Quality(q.min(100));
        }
        "--bitrate" => {
            let two_pass = matches!(o.rate, RateControl::Bitrate { two_pass: true, .. });
            o.rate = RateControl::Bitrate {
                kbps: number(flag, v)?,
                two_pass,
            };
        }
        "--two-pass" => {
            let kbps = match o.rate {
                RateControl::Bitrate { kbps, .. } => kbps,
                _ => return Err("--two-pass goes after --bitrate".into()),
            };
            o.rate = RateControl::Bitrate {
                kbps,
                two_pass: true,
            };
        }
        "--profile" => o.rate = RateControl::Profile(number(flag, v)?),
        "--size" => {
            o.size = Some(pair(flag, v)?);
            o.short_side = None;
        }
        "--height" => {
            o.short_side = Some(number(flag, v)?);
            o.size = None;
        }
        "--display" => o.display = Some(pair(flag, v)?),
        "--scaler" => {
            let from = [
                ("bilinear", Scaler::Bilinear),
                ("bicubic", Scaler::Bicubic),
                ("lanczos", Scaler::Lanczos),
            ];
            o.scaler = pick(flag, v, &from)?;
        }
        "--fps" => o.fps = Some(rate(flag, v)?),
        "--max-fps" => o.max_fps = Some(rate(flag, v)?),
        "--audio" => {
            use AudioCodec as A;
            let from = [
                ("copy", AudioTarget::Copy),
                ("none", AudioTarget::Drop),
                ("aac", encode(A::Aac)),
                ("opus", encode(A::Opus)),
                ("mp3", encode(A::Mp3)),
                ("ac3", encode(A::Ac3)),
                ("eac3", encode(A::Eac3)),
                ("flac", encode(A::Flac)),
                ("mp2", encode(A::Mp2)),
                ("alac", encode(A::Alac)),
                ("vorbis", encode(A::Vorbis)),
                ("pcm", encode(A::Pcm)),
            ];
            o.audio = pick(flag, v, &from)?;
        }
        "--audio-bitrate" => {
            let n = number(flag, v)?;
            audio(o, |kbps, _, _| *kbps = n);
        }
        "--channels" => {
            let n = number(flag, v)?;
            audio(o, |_, channels, _| *channels = Some(n));
        }
        "--sample-rate" => {
            let n = number(flag, v)?;
            audio(o, |_, _, sample_rate| *sample_rate = Some(n));
        }
        "--hdr" => {
            let from = [("keep", HdrMode::Keep), ("sdr", HdrMode::ToneMap)];
            o.hdr = pick(flag, v, &from)?;
        }
        "--deinterlace" => o.deinterlace = true,
        "--auto-deinterlace" => o.auto_deinterlace = true,
        "--detelecine" => {
            let from = [
                ("pullup", Detelecine::Pullup),
                ("fieldmatch", Detelecine::FieldMatch),
            ];
            o.filters.detelecine = Some(pick(flag, v, &from)?);
        }
        "--deinterlace-filter" => {
            use DeinterlaceMethod as M;
            let from = [
                ("yadif", M::Yadif),
                ("bwdif", M::Bwdif),
                ("w3fdif", M::W3fdif),
                ("estdif", M::Estdif),
            ];
            deinterlace(&mut o.filters).method = pick(flag, v, &from)?;
        }
        "--bob" => deinterlace(&mut o.filters).bob = true,
        "--combed-only" => deinterlace(&mut o.filters).combed_only = true,
        "--flagged-only" => deinterlace(&mut o.filters).flagged_only = true,
        "--deblock" => o.filters.deblock = Some(strength(flag, v)?),
        "--chroma-smooth" => o.filters.chroma_smooth = Some(strength(flag, v)?),
        "--denoise" => {
            let (method, strength) = with_strength(flag, v)?;
            let from = [
                ("hqdn3d", DenoiseMethod::Hqdn3d),
                ("nlmeans", DenoiseMethod::Nlmeans),
            ];
            o.filters.denoise = Some(Denoise {
                method: pick(flag, method, &from)?,
                strength,
            });
        }
        "--sharpen" => {
            let (method, strength) = with_strength(flag, v)?;
            let from = [
                ("unsharp", SharpenMethod::Unsharp),
                ("cas", SharpenMethod::Cas),
            ];
            o.filters.sharpen = Some(Sharpen {
                method: pick(flag, method, &from)?,
                strength,
            });
        }
        "--crop" => {
            let sides: Vec<&str> = v.split(':').collect();
            let [l, r, t, b] = sides[..] else {
                return Err(format!("--crop takes LEFT:RIGHT:TOP:BOTTOM, not {v}"));
            };
            let crop = &mut o.filters.crop;
            (crop.left, crop.right) = (number(flag, l)?, number(flag, r)?);
            (crop.top, crop.bottom) = (number(flag, t)?, number(flag, b)?);
        }
        "--rotate" => {
            let from = [
                ("90", Rotate::Quarter),
                ("180", Rotate::Half),
                ("270", Rotate::ThreeQuarters),
            ];
            o.filters.rotate = pick(flag, v, &from)?;
        }
        "--hflip" => o.filters.hflip = true,
        "--vflip" => o.filters.vflip = true,
        "--grayscale" => o.filters.grayscale = true,
        "--interlace" => {
            let from = [("top", FieldOrder::Top), ("bottom", FieldOrder::Bottom)];
            o.filters.interlace = Some(pick(flag, v, &from)?);
        }
        _ => return Err(format!("unknown option {flag}")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &str) -> Result<Options, String> {
        let mut it = args.split_whitespace().map(String::from);
        let mut options = Options::default();
        while let Some(flag) = it.next() {
            if !options.take(&flag, &mut || it.next())? {
                return Err(format!("unknown option {flag}"));
            }
        }
        options.check()?;
        Ok(options)
    }

    #[test]
    fn every_flag_in_the_usage_text_is_understood() {
        let flags = USAGE
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|w| w.starts_with("--"));
        for flag in flags {
            if ["--export", "--list-presets"].contains(&flag) {
                continue;
            }
            let mut options = Options::default();
            let known = options.take(flag, &mut || None);
            assert_ne!(known, Ok(false), "{flag}");
        }
    }

    #[test]
    fn deleting_needs_a_yes_and_mistakes_are_refused() {
        assert!(parse("--after delete").is_err());
        assert!(parse("--after delete --yes").is_ok());
        assert!(parse("--codec h265x").is_err());
        assert!(parse("--crop 1:2:3").is_err());
        assert!(parse("--mode").is_err());
    }

    #[test]
    fn reencode_flags_build_on_each_other() {
        let o = parse("--codec hevc --bitrate 4000 --two-pass --size 1280x720 --audio-bitrate 96")
            .unwrap();
        assert!(o.reencodes);
        let mut t = TranscodeOptions::default();
        for (flag, value) in &o.reencode {
            change(&mut t, flag, value).unwrap();
        }
        assert_eq!(t.codec, VideoCodec::Hevc);
        assert_eq!(
            t.rate,
            RateControl::Bitrate {
                kbps: 4000,
                two_pass: true
            }
        );
        assert_eq!(t.size, Some((1280, 720)));
        assert!(matches!(t.audio, AudioTarget::Encode { kbps: 96, .. }));
    }
}
