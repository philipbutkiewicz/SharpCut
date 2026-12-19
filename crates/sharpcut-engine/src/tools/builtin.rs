//! The presets that come with the app. Never written to `presets.ron`.

use sharpcut_media::Rational;
use sharpcut_media::export::Container;
use sharpcut_media::transcode::{AudioCodec, AudioTarget, RateControl, Speed, VideoCodec};

use super::TranscodeOptions;

/// In the order listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Everyday,
    Large,
    Gameplay,
    Recordings,
    Smaller,
    Archive,
    Web,
    Editing,
    Gif,
    DvdSize,
    Dvd,
}

/// What the app adds to the name, in the user's language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    None,
    Recommended,
    SourceSize,
}

#[derive(Clone, Debug)]
pub struct BuiltIn {
    pub group: Group,
    pub name: String,
    pub tag: Tag,
    pub options: TranscodeOptions,
}

type Fps = Option<(i32, i32)>;

const FILM: Fps = Some((24_000, 1001));
const F24: Fps = Some((24, 1));
const F25: Fps = Some((25, 1));
const NTSC: Fps = Some((30_000, 1001));
const F30: Fps = Some((30, 1));
const F50: Fps = Some((50, 1));
const NTSC_HIGH: Fps = Some((60_000, 1001));
const F60: Fps = Some((60, 1));
const F120: Fps = Some((120, 1));

fn label(short: u32) -> String {
    match short {
        2160 => "4K".into(),
        short => format!("{short}p"),
    }
}

fn rate_label(fps: Fps) -> &'static str {
    match fps {
        FILM => " 23.976",
        F24 => " 24",
        F25 => " 25",
        NTSC => " 29.97",
        F30 => " 30",
        F50 => " 50",
        NTSC_HIGH => " 59.94",
        F60 => " 60",
        F120 => " 120",
        _ => "",
    }
}

fn video(
    container: Container,
    codec: VideoCodec,
    quality: u8,
    audio: AudioTarget,
) -> TranscodeOptions {
    TranscodeOptions {
        container,
        codec,
        rate: RateControl::Quality(quality),
        audio,
        auto_deinterlace: true,
        ..TranscodeOptions::default()
    }
}

fn encode(codec: AudioCodec, kbps: u32) -> AudioTarget {
    AudioTarget::Encode {
        codec,
        kbps,
        channels: None,
        sample_rate: None,
    }
}

pub fn builtins() -> Vec<BuiltIn> {
    use Container as C;
    use VideoCodec as V;
    let mut list = Vec::new();
    let mut add = |group, name: String, tag, options| {
        list.push(BuiltIn {
            group,
            name,
            tag,
            options,
        });
    };
    let sized = |mut o: TranscodeOptions, short: u32, fps: Fps| {
        o.short_side = Some(short);
        o.fps = fps.map(|(n, d)| Rational::new(n, d));
        o
    };

    let everyday = video(C::Mp4, V::H264, 70, encode(AudioCodec::Aac, 192));
    let rows = |short, rates: &[Fps]| rates.iter().map(move |&f| (short, f)).collect::<Vec<_>>();
    add(
        Group::Everyday,
        label(1080),
        Tag::Recommended,
        sized(everyday.clone(), 1080, None),
    );
    let hd = [FILM, F24, F25, NTSC, F30, F50, NTSC_HIGH, F60];
    for (short, fps) in [rows(1080, &hd), rows(720, &[F30, F50, NTSC_HIGH, F60])].concat() {
        let name = label(short) + rate_label(fps);
        add(
            Group::Everyday,
            name,
            Tag::None,
            sized(everyday.clone(), short, fps),
        );
    }
    for (short, fps) in [rows(2160, &hd), rows(1440, &[F30, F60])].concat() {
        let name = label(short) + rate_label(fps);
        add(
            Group::Large,
            name,
            Tag::None,
            sized(everyday.clone(), short, fps),
        );
    }

    let gameplay = video(C::Mp4, V::H264, 80, encode(AudioCodec::Aac, 192));
    for short in [1080, 1440, 2160] {
        for fps in [F60, F120] {
            let name = format!("{}{} HQ", label(short), rate_label(fps));
            add(
                Group::Gameplay,
                name,
                Tag::None,
                sized(gameplay.clone(), short, fps),
            );
        }
    }

    // Source size and rate, so that nothing is scaled or made up.
    for (name, o) in [
        (
            "TV/DVD H.264",
            video(C::Mkv, V::H264, 72, AudioTarget::Copy),
        ),
        ("TV/DVD HEVC", video(C::Mkv, V::Hevc, 70, AudioTarget::Copy)),
        (
            "CCTV H.264",
            video(C::Mp4, V::H264, 60, encode(AudioCodec::Aac, 64)),
        ),
        (
            "CCTV HEVC",
            video(C::Mp4, V::Hevc, 62, encode(AudioCodec::Aac, 64)),
        ),
    ] {
        add(Group::Recordings, name.into(), Tag::SourceSize, o);
    }

    for (codec, name, shorts) in [
        (V::Hevc, "HEVC", &[2160, 1440, 1080, 720][..]),
        (V::Av1, "AV1", &[2160, 1080][..]),
    ] {
        let o = video(C::Mp4, codec, 65, encode(AudioCodec::Aac, 128));
        for &short in shorts {
            let name = format!("{name} {}", label(short));
            add(
                Group::Smaller,
                name,
                Tag::None,
                sized(o.clone(), short, None),
            );
        }
    }

    // Kept as recorded, fields too.
    let mut archive = video(C::Mkv, V::Hevc, 85, AudioTarget::Copy);
    archive.speed = Speed::Slow;
    archive.auto_deinterlace = false;
    add(
        Group::Archive,
        "HEVC MKV".into(),
        Tag::SourceSize,
        archive.clone(),
    );
    archive.codec = V::Ffv1;
    archive.speed = Speed::default();
    add(Group::Archive, "FFV1 MKV".into(), Tag::SourceSize, archive);

    let web = video(C::WebM, V::Vp9, 75, encode(AudioCodec::Opus, 128));
    for short in [2160, 1440, 1080, 720] {
        let name = format!("WebM {}", label(short));
        add(Group::Web, name, Tag::None, sized(web.clone(), short, None));
    }

    for (codec, profile, name) in [
        (V::ProRes, 0, "ProRes 422 Proxy"),
        (V::ProRes, 2, "ProRes 422"),
        (V::ProRes, 3, "ProRes 422 HQ"),
        (V::DnxHr, 2, "DNxHR SQ"),
        (V::DnxHr, 3, "DNxHR HQ"),
    ] {
        let mut o = video(C::Mov, codec, 70, encode(AudioCodec::Pcm, 192));
        o.rate = RateControl::Profile(profile);
        // Fields are kept, which DNxHR cannot.
        o.auto_deinterlace = codec == V::DnxHr;
        add(Group::Editing, name.into(), Tag::None, o);
    }

    let mut gif = video(C::Gif, V::Gif, 70, AudioTarget::Drop);
    gif.max_fps = Some(Rational::new(15, 1));
    add(
        Group::Gif,
        "GIF 480p".into(),
        Tag::None,
        sized(gif.clone(), 480, None),
    );
    add(Group::Gif, "GIF".into(), Tag::SourceSize, gif);

    let rasters = [("NTSC", 480, NTSC), ("PAL", 576, F25)];
    let shapes = [("16:9", (16, 9)), ("4:3", (4, 3))];
    for (standard, height, fps) in rasters {
        for (shape, display) in shapes {
            let mut o = everyday.clone();
            o.size = Some((720, height));
            o.fps = fps.map(|(n, d)| Rational::new(n, d));
            o.display = Some(display);
            add(
                Group::DvdSize,
                format!("{standard} {shape} MP4"),
                Tag::None,
                o,
            );
        }
    }
    for (standard, height, fps) in rasters {
        for (shape, display) in shapes {
            let mut o = video(C::MpegPs, V::Mpeg2, 70, encode(AudioCodec::Ac3, 448));
            o.size = Some((720, height));
            o.fps = fps.map(|(n, d)| Rational::new(n, d));
            o.display = Some(display);
            o.rate = RateControl::Bitrate {
                kbps: 6000,
                two_pass: false,
            };
            o.hdr = sharpcut_media::transcode::HdrMode::ToneMap;
            if let AudioTarget::Encode { sample_rate, .. } = &mut o.audio {
                *sample_rate = Some(48_000);
            }
            add(Group::Dvd, format!("{standard} DVD {shape}"), Tag::None, o);
        }
    }
    list
}
