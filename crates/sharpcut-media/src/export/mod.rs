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
pub mod spscrop;
pub mod streams;

pub type CancelCheck<'a> = &'a (dyn Fn() -> bool + Sync);

/// What a copy of whole files found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// A source is damaged or cut off: the output holds less than it promises.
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
    /// MPEG-2 program stream, as on a DVD.
    MpegPs,
    Avi,
    Flv,
    /// WMV and WMA files.
    Asf,
    /// Ogg video, `.ogv`.
    Ogg,
    /// MPEG-TS with the 4-byte timestamp prefix of AVCHD and Blu-ray, `.m2ts`.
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

    /// Containers that drop another container's crop, which is warned about.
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

    /// Containers that drop a rotation and flips, as measured.
    pub fn loses_rotation(self) -> bool {
        !matches!(
            self,
            Container::Mp4 | Container::Mov | Container::Mkv | Container::WebM
        )
    }

    /// A crop of the picture, next to the one inside the video.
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
    /// Start is a keyframe.
    Copy,
    /// Start moved to the actual start.
    KeyframeSnap,
    /// Copy from the previous keyframe and hide the lead-in (MP4/MOV).
    EditList {
        lead_in_frames: u32,
    },
    BoundaryReencode {
        frames: u32,
        codec: String,
        encoder: String,
    },
    /// Every frame is re-encoded.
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
    /// Per-frame HDR metadata a re-encode cannot keep, e.g. Dolby Vision profile 7.
    DynamicHdr,
    /// More than one layer (spatial video).
    Multiview,
    /// The keyframe is not one decoding can restart at.
    NoCleanStart,
}
