use std::path::PathBuf;

use sharpcut_media::{Rational, Timestamp};

use crate::markers::Marker;
use crate::segments::ClipId;
use crate::tools::detect::DetectOptions;

#[derive(Clone, Debug)]
pub struct DetectRequest {
    /// `None` is the clip under the playhead.
    pub files: Option<Vec<PathBuf>>,
    pub options: DetectOptions,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MarkerSpan {
    pub index: usize,
    pub clip: ClipId,
    pub start: Timestamp,
    pub end: Timestamp,
    pub marker: Marker,
}

pub fn time(seconds: Rational) -> Timestamp {
    Timestamp::new(seconds.num as i64, Rational::new(1, seconds.den))
}
