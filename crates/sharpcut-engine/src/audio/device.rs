//! What exclusive mode needs from a platform, and what a platform gets to play.

use std::sync::{Arc, Mutex};
use std::time::Duration;

#[cfg(any(target_os = "macos", windows))]
use super::Lost;
use super::Renderer;
use super::format::{Dither, HwFormat};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct HwDevice {
    /// What the hardware takes in exclusive mode.
    pub formats: Vec<HwFormat>,
    /// What the system has it set to.
    pub current: Option<HwFormat>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HwError {
    NotFound,
    /// Another program holds the device.
    Busy,
    Failed,
}

/// Dropping it stops playback and gives the device back as it was.
pub(crate) trait HwStream {}

/// `None` is the system's default output device.
pub(crate) trait HwDriver: Send + Sync {
    fn device(&self, name: Option<&str>) -> Result<HwDevice, HwError>;

    /// The default device's name, where holding a device changes which one the system reports.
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
    /// Fills `out`; `latency` is how long until it is heard.
    pub(crate) fn render(&mut self, out: &mut [f32], latency: Duration) {
        self.renderer.fill_report(out, latency);
        if let Some(d) = &mut self.dither {
            d.dither_16(out);
        }
    }

    /// For a listener that must not wait for the device callback's lock.
    #[cfg(any(target_os = "macos", windows))]
    pub(super) fn lost_handle(&self) -> Arc<Lost> {
        self.renderer.feed.lost.clone()
    }

    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub(crate) fn lost(&self) {
        self.renderer.feed.lost.fire();
    }
}
