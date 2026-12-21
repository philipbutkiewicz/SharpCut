use sharpcut_engine::player::{PresentedFrame, VideoSink};

use crate::gpu::{FramePresenter, PresentError};

pub struct SlintSink {
    presenter: FramePresenter,
}

impl SlintSink {
    pub fn new(presenter: FramePresenter) -> SlintSink {
        SlintSink { presenter }
    }
}

impl VideoSink for SlintSink {
    fn present(&self, frame: PresentedFrame) {
        let _ = self.try_present(frame);
    }

    // Only a passing failure hands the frame back: any other would fail again every time.
    fn try_present(&self, frame: PresentedFrame) -> Option<PresentedFrame> {
        match self.presenter.present(&frame.picture, frame.rotation) {
            Err(PresentError::Busy | PresentError::Dropped) => Some(frame),
            _ => None,
        }
    }
}
