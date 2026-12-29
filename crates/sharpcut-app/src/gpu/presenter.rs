use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use sharpcut_media::VideoPicture;
use sharpcut_media::capture::turn;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, Weak};

use super::Importer;
use crate::{AppState, MainWindow};

/// Two queued for the UI plus one on screen; Slint may still draw the previous one, so up
/// to `MAX_HELD + 1` decoder surfaces live (asserted below). A 4K RGBA buffer is 33 MB.
const MAX_HELD: u32 = 3;
/// Rides out a slow UI frame without letting a stuck UI freeze playback.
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

    /// `None` after `stall` means the cap held and the caller must drop its frame.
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

    /// Blocks up to `STALL_LIMIT` while the cap is reached, then drops the frame.
    pub fn present(&self, picture: &VideoPicture, rotation: u16) -> Result<(), PresentError> {
        let Some(slot) = self.in_flight.acquire(MAX_HELD, STALL_LIMIT) else {
            self.counters.dropped.fetch_add(1, Ordering::Relaxed);
            return Err(PresentError::Dropped);
        };
        let pixels = self.import(picture, rotation).map_err(|e| {
            self.counters
                .import_failures
                .fetch_add(1, Ordering::Relaxed);
            if self.importer.busy() {
                PresentError::Busy
            } else {
                e
            }
        })?;
        let rotation = if self.importer.needs_turned() {
            0
        } else {
            rotation
        };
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

    fn import(&self, picture: &VideoPicture, rotation: u16) -> Result<Pixels, PresentError> {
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
                if self.importer.needs_turned() && rotation != 0 {
                    let (data, width, height) = turn::<4>(data, *width, *height, rotation);
                    return Ok(Pixels::Cpu(SharedPixelBuffer::clone_from_slice(
                        &data, width, height,
                    )));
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

    struct NoImporter {
        needs_turned: bool,
    }

    impl Importer for NoImporter {
        fn import(
            &self,
            _: &ffmpeg_next::frame::Video,
        ) -> Result<slint::wgpu_30::wgpu::Texture, String> {
            Err("asked to import".into())
        }

        fn needs_turned(&self) -> bool {
            self.needs_turned
        }
    }

    fn pixels(needs_turned: bool, rotation: u16) -> (u32, u32, Vec<u8>) {
        let importer = Arc::new(NoImporter { needs_turned });
        let presenter = FramePresenter::new(Weak::default(), importer);
        let picture = VideoPicture::Rgba {
            width: 2,
            height: 1,
            data: vec![1, 2, 3, 255, 4, 5, 6, 255],
        };
        let Ok(Pixels::Cpu(buffer)) = presenter.import(&picture, rotation) else {
            panic!("expected pixels in memory");
        };
        (buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
    }

    #[test]
    fn a_software_picture_is_uploaded_without_the_importer() {
        let plain = vec![1, 2, 3, 255, 4, 5, 6, 255];
        assert_eq!(pixels(false, 0), (2, 1, plain.clone()));
        assert_eq!(pixels(false, 90), (2, 1, plain));
    }

    #[test]
    fn a_window_that_cannot_turn_gets_the_picture_turned() {
        let swapped = vec![4, 5, 6, 255, 1, 2, 3, 255];
        assert_eq!(pixels(true, 0), (2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]));
        assert_eq!(pixels(true, 90), (1, 2, vec![1, 2, 3, 255, 4, 5, 6, 255]));
        assert_eq!(pixels(true, 180), (2, 1, swapped.clone()));
        assert_eq!(pixels(true, 270), (1, 2, swapped));
    }
}
