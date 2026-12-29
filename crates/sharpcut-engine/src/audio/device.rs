use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(any(target_os = "macos", windows))]
use super::Lost;
use super::Renderer;
use super::format::{Dither, HwFormat};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HwDevice {
    pub formats: Vec<HwFormat>,
    pub current: Option<HwFormat>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HwError {
    NotFound,
    Busy,
    Failed,
}

pub(crate) trait HwStream {}

pub(crate) trait HwDriver: Send + Sync {
    fn device(&self, name: Option<&str>) -> Result<HwDevice, HwError>;

    fn default_name(&self) -> Option<String> {
        None
    }

    /// `source` is rendered as interleaved f32 in the rate and channels of `format`.
    /// On failure nothing may hold on to `source`.
    fn open(
        &self,
        name: Option<&str>,
        format: HwFormat,
        source: SharedSource,
    ) -> Result<Box<dyn HwStream>, HwError>;
}

/// Locked by the device callback only, so it never waits there.
pub(crate) type SharedSource = Arc<Mutex<Source>>;

pub(crate) struct Source {
    pub(super) renderer: Renderer,
    pub(super) dither: Option<Dither>,
}

impl Source {
    /// `latency` is how long until `out` is heard.
    pub(crate) fn render(&mut self, out: &mut [f32], latency: Duration) {
        self.renderer.fill_report(out, latency);
        if let Some(d) = &mut self.dither {
            d.dither_16(out);
        }
    }

    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn lost_handle(&self) -> Arc<Lost> {
        self.renderer.feed.lost.clone()
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn lost(&self) {
        self.renderer.feed.lost.fire();
    }
}
