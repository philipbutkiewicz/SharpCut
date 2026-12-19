use crate::time::Timestamp;

#[derive(Clone, Debug)]
pub struct Chapter {
    pub start: Timestamp,
    pub end: Timestamp,
    pub title: String,
}
