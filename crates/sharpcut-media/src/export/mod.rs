pub mod chapters;
pub mod containers;
pub mod copy;
pub mod cutplan;
pub mod editlist;
mod hevc;
pub mod index;
pub mod join;
mod movdovi;
pub mod mux;
pub mod remux;
pub mod reshape;
pub mod splice;
pub mod split;
pub mod spscrop;
mod start;
pub mod streams;

pub type CancelCheck<'a> = &'a (dyn Fn() -> bool + Sync);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    pub source_short: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamType {
    Video,
    Audio,
    Subtitle,
    Data,
    AttachedPic,
    Attachment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Container {
    Mp4,
    Mov,
    Mkv,
    WebM,
    MpegTs,
    MpegPs,
    Avi,
    Flv,
    Asf,
    Ogg,
    M2ts,
    Gif,
}

impl Container {
    pub fn ext(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mov => "mov",
            Container::Mkv => "mkv",
            Container::WebM => "webm",
            Container::MpegTs => "ts",
            Container::MpegPs => "mpg",
            Container::Avi => "avi",
            Container::Flv => "flv",
            Container::Asf => "wmv",
            Container::Ogg => "ogv",
            Container::M2ts => "m2ts",
            Container::Gif => "gif",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Container::Mp4 => "MP4",
            Container::Mov => "MOV",
            Container::Mkv => "MKV",
            Container::WebM => "WebM",
            Container::MpegTs => "MPEG-TS",
            Container::MpegPs => "MPG",
            Container::Avi => "AVI",
            Container::Flv => "FLV",
            Container::Asf => "WMV",
            Container::Ogg => "OGV",
            Container::M2ts => "M2TS",
            Container::Gif => "GIF",
        }
    }

    pub fn is_ts(self) -> bool {
        matches!(self, Container::MpegTs | Container::M2ts)
    }

    pub fn loses_crop(self) -> bool {
        self.is_ts()
            || matches!(
                self,
                Container::Flv
                    | Container::Asf
                    | Container::MpegPs
                    | Container::Avi
                    | Container::Ogg
            )
    }

    pub fn loses_rotation(self) -> bool {
        !matches!(
            self,
            Container::Mp4 | Container::Mov | Container::Mkv | Container::WebM
        )
    }

    pub fn keeps_crop(self) -> bool {
        matches!(self, Container::Mp4 | Container::Mov | Container::Mkv)
    }

    pub fn supports_chapters(self) -> bool {
        matches!(self, Container::Mp4 | Container::Mov | Container::Mkv)
    }

    pub fn supports_edit_list(self) -> bool {
        matches!(self, Container::Mp4 | Container::Mov)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CutMode {
    #[default]
    Keyframe,
    Exact,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SnapMode {
    Nearest,
    #[default]
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq)]
pub enum VideoMethod {
    Copy,
    KeyframeSnap,
    EditList {
        lead_in_frames: u32,
    },
    BoundaryReencode {
        frames: u32,
        codec: String,
        encoder: String,
    },
    Reencode {
        encoder: String,
    },
    Unsupported(UnsupportedReason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnsupportedReason {
    NoEncoder,
    CodecNotSupported,
    NotDecodableFromKeyframe,
    NoVideoInRange,
    ParamsCannotMatch,
    DynamicHdr,
    Multiview,
    NoCleanStart,
}
