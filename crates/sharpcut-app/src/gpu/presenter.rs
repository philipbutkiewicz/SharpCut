use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sharpcut_media::VideoPicture;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use super::Importer;
use crate::{AppState, MainWindow};

/// Hard cap on frames this presenter holds: up to two queued for the UI thread plus
/// the one on screen. A hardware frame stays pinned until the next image replaces
/// it, and Slint may still be drawing the previous texture, so at most
/// `MAX_HELD + 1` decoder surfaces are alive, which the assert below keeps inside
/// the decoder's spare surfaces. A 4K RGBA buffer is about 33 MB.
const MAX_HELD: u32 = 3;
/// Long enough to ride out a slow UI frame, short enough that a stuck UI does not freeze playback.
const STALL_LIMIT: Duration = Duration::from_secs(2);

const _: () = assert!((MAX_HELD as i32) < sharpcut_media::hw::EXTRA_HW_FRAMES);

struct InFlight {
    count: Mutex<u32>,
    freed: Condvar,
}

impl InFlight {
    fn new() -> InFlight {
        InFlight {
            count: Mutex::new(0),
            freed: Condvar::new(),
        }
    }

    /// Waits for a free slot for at most `stall`. `None` means the cap held and the
    /// caller must drop its frame, so the count never exceeds `limit`.
    fn acquire(self: &Arc<Self>, limit: u32, stall: Duration) -> Option<SlotGuard> {
        let mut n = self.count.lock().unwrap();
        let start = Instant::now();
        while *n >= limit {
            let left = stall.checked_sub(start.elapsed())?;
            n = self
                .freed
                .wait_timeout(n, left.min(Duration::from_millis(50)))
                .unwrap()
                .0;
        }
        *n += 1;
        Some(SlotGuard(self.clone()))
    }

    #[cfg(test)]
    fn held(&self) -> u32 {
        *self.count.lock().unwrap()
    }
}

/// Releases its slot exactly once, whether the frame is shown, replaced, or its
/// closure is dropped unrun or unwinds.
struct SlotGuard(Arc<InFlight>);

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut n = self.0.count.lock().unwrap();
        *n -= 1;
        self.0.freed.notify_all();
    }
}

enum Pixels {
    Cpu(SharedPixelBuffer<Rgba8Pixel>),
    Gpu(slint::wgpu_30::wgpu::Texture),
}

#[derive(Debug, PartialEq, Eq)]
pub enum PresentError {
    Dropped,
    /// The import can work if tried again.
    Busy,
    Import(String),
    EventLoopGone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PresentStats {
    pub dropped: u64,
    pub import_failures: u64,
    pub slint_failures: u64,
}

#[derive(Default)]
struct Counters {
    dropped: AtomicU64,
    import_failures: AtomicU64,
    slint_failures: AtomicU64,
}

#[derive(Clone)]
pub struct FramePresenter {
    ui: Weak<MainWindow>,
    importer: Arc<dyn Importer>,
    in_flight: Arc<InFlight>,
    shown: Arc<Mutex<Option<SlotGuard>>>,
    counters: Arc<Counters>,
}

impl FramePresenter {
    pub fn new(ui: Weak<MainWindow>, importer: Arc<dyn Importer>) -> FramePresenter {
        FramePresenter {
            ui,
            importer,
            in_flight: Arc::new(InFlight::new()),
            shown: Arc::new(Mutex::new(None)),
            counters: Arc::new(Counters::default()),
        }
    }

    pub fn stats(&self) -> PresentStats {
        PresentStats {
            dropped: self.counters.dropped.load(Ordering::Relaxed),
            import_failures: self.counters.import_failures.load(Ordering::Relaxed),
            slint_failures: self.counters.slint_failures.load(Ordering::Relaxed),
        }
    }

    /// Imports on the calling thread, then queues the image for the UI thread.
    /// Blocks up to two seconds while `MAX_HELD` frames are held; after that the
    /// frame is dropped (and its decoder surface released) rather than exceeding the cap.
    pub fn present(&self, picture: &VideoPicture, rotation: u16) -> Result<(), PresentError> {
        let Some(slot) = self.in_flight.acquire(MAX_HELD, STALL_LIMIT) else {
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            return Err(PresentError::Dropped);
        };
        let pixels = self.import(picture).map_err(|e| {
            self.counters
                .import_failures
                .fetch_add(1, Ordering::Relaxed);
            if self.importer.busy() {
                PresentError::Busy
            } else {
                e
            }
        })?;
        let ui = self.ui.clone();
        let shown = self.shown.clone();
        let counters = self.counters.clone();
        slint::invoke_from_event_loop(move || {
            let Some(win) = ui.upgrade() else { return };
            let image = match pixels {
                Pixels::Cpu(buffer) => Image::from_rgba8(buffer),
                Pixels::Gpu(texture) => match Image::try_from(texture) {
                    Ok(image) => image,
                    Err(_) => {
                        counters.slint_failures.fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                },
            };
            let state = win.global::<AppState>();
            state.set_video_rotation(i32::from(rotation));
            state.set_video_frame(image);
            crate::modal_paint::frame_shown(win.window());
            *shown.lock().unwrap() = Some(slot);
        })
        .map_err(|_| PresentError::EventLoopGone)
    }

    fn import(&self, picture: &VideoPicture) -> Result<Pixels, PresentError> {
        match picture {
            VideoPicture::Rgba {
                width,
                height,
                data,
            } => {
                if data.len() != *width as usize * *height as usize * 4 {
                    return Err(PresentError::Import(
                        "RGBA buffer does not match its size".into(),
                    ));
                }
                Ok(Pixels::Cpu(SharedPixelBuffer::clone_from_slice(
                    data, *width, *height,
                )))
            }
            VideoPicture::Hardware(frame) => self
                .importer
                .import(frame.as_ffmpeg())
                .map(Pixels::Gpu)
                .map_err(PresentError::Import),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn short() -> Duration {
        Duration::from_millis(60)
    }

    #[test]
    fn acquire_below_the_limit_does_not_block() {
        let f = Arc::new(InFlight::new());
        let t = Instant::now();
        let _a = f.acquire(2, Duration::from_secs(5)).unwrap();
        let _b = f.acquire(2, Duration::from_secs(5)).unwrap();
        assert!(t.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn acquire_at_the_limit_blocks_until_a_release() {
        let f = Arc::new(InFlight::new());
        let a = f.acquire(2, Duration::from_secs(5)).unwrap();
        let _b = f.acquire(2, Duration::from_secs(5)).unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            drop(a);
        });
        let t = Instant::now();
        assert!(f.acquire(2, Duration::from_secs(5)).is_some());
        assert!(t.elapsed() >= Duration::from_millis(100));
        releaser.join().unwrap();
    }

    #[test]
    fn a_stalled_ui_never_pushes_the_held_count_past_the_cap() {
        let f = Arc::new(InFlight::new());
        let mut kept = Vec::new();
        let mut dropped = 0;
        for _ in 0..20 {
            match f.acquire(MAX_HELD, short()) {
                Some(g) => kept.push(g),
                None => dropped += 1,
            }
            assert!(f.held() <= MAX_HELD);
        }
        assert_eq!(kept.len() as u32, MAX_HELD);
        assert_eq!(dropped, 20 - MAX_HELD);
    }

    #[test]
    fn dropping_a_guard_releases_exactly_once_even_on_unwind() {
        let f = Arc::new(InFlight::new());
        let g = f.acquire(2, short()).unwrap();
        let f2 = f.clone();
        let r = thread::spawn(move || {
            let _g = g;
            let _keep = f2;
            panic!("closure panicked");
        })
        .join();
        assert!(r.is_err());
        assert_eq!(f.held(), 0);
    }

    struct NoImporter;

    impl Importer for NoImporter {
        fn import(
            &self,
            _: &ffmpeg_next::frame::Video,
        ) -> Result<slint::wgpu_30::wgpu::Texture, String> {
            Err("asked to import".into())
        }
    }

    #[test]
    fn a_software_picture_is_uploaded_without_the_importer() {
        let presenter = FramePresenter::new(Weak::default(), Arc::new(NoImporter));
        let picture = VideoPicture::Rgba {
            width: 2,
            height: 1,
            data: vec![1, 2, 3, 255, 4, 5, 6, 255],
        };
        let Ok(Pixels::Cpu(buffer)) = presenter.import(&picture) else {
            panic!("expected pixels in memory");
        };
        assert_eq!((buffer.width(), buffer.height()), (2, 1));
        assert_eq!(buffer.as_bytes(), [1, 2, 3, 255, 4, 5, 6, 255]);
    }
}
