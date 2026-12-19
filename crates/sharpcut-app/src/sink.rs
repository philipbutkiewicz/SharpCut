use sharpcut_engine::player::{PresentedFrame, VideoSink};

use crate::gpu::FramePresenter;

pub struct SlintSink {
    presenter: FramePresenter,
}

impl SlintSink {
    pub fn new(presenter: FramePresenter) -> SlintSink {
        SlintSink { presenter }
    }
}

impl VideoSink for SlintSink {
    // A dropped frame is the presenter's backpressure rule, not a failure to report.
    fn present(&self, frame: PresentedFrame) {
        let _ = self.presenter.present(frame.picture, frame.rotation);
    }
}
