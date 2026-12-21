#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaError {
    Open,
    NotFound,
    Denied,
    /// Not a media format, or too damaged to read as one.
    Unrecognized,
    NoStreams,
    NoVideo,
    Seek,
    Decode,
    HwFailed,
    Truncated {
        partial: bool,
    },
    Io,
    BadSpeed,
    Cancelled,
    DiskFull,
    Unsupported,
    Mux,
    /// Join: that input has video its edit list does not show.
    HiddenFrames {
        input: usize,
    },
    /// Join: that input's timestamps start over midway.
    ClockRestart {
        input: usize,
    },
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self {
            MediaError::Open => "Open",
            MediaError::NotFound => "NotFound",
            MediaError::Denied => "Denied",
            MediaError::Unrecognized => "Unrecognized",
            MediaError::NoStreams => "NoStreams",
            MediaError::NoVideo => "NoVideo",
            MediaError::Seek => "Seek",
            MediaError::Decode => "Decode",
            MediaError::HwFailed => "HwFailed",
            MediaError::Truncated { .. } => "Truncated",
            MediaError::Io => "Io",
            MediaError::BadSpeed => "BadSpeed",
            MediaError::Cancelled => "Cancelled",
            MediaError::DiskFull => "DiskFull",
            MediaError::Unsupported => "Unsupported",
            MediaError::Mux => "Mux",
            MediaError::HiddenFrames { .. } => "HiddenFrames",
            MediaError::ClockRestart { .. } => "ClockRestart",
        };
        f.write_str(name)
    }
}

impl std::error::Error for MediaError {}
