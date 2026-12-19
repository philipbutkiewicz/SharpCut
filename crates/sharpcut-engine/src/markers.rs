//! Ranges that tools find in a file.

use serde::{Deserialize, Serialize};
use sharpcut_media::{Rational, Timestamp};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarkerKind {
    Blank,
    Frozen,
    LowMotion,
    Quiet,
    Object,
}

/// Seconds from the start of the file.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Marker {
    pub kind: MarkerKind,
    pub start: Rational,
    pub end: Rational,
    pub label: String,
    pub confidence: f32,
}

/// Times compare by value.
impl PartialEq for Marker {
    fn eq(&self, other: &Marker) -> bool {
        let at = |r: Rational| Timestamp::new(1, r);
        self.kind == other.kind
            && at(self.start) == at(other.start)
            && at(self.end) == at(other.end)
            && self.label == other.label
            && self.confidence == other.confidence
    }
}
