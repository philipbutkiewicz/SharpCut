use std::path::PathBuf;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::bind::{on_event, previews};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::ClipId;
use sharpcut_engine::player::{ClipSpan, Event, PresentedFrame, VideoSink};
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::{ProjectInfo, SessionEvent};
use sharpcut_engine::settings::Settings;
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::platform::WindowEvent;
use slint::{ComponentHandle, LogicalPosition, Model, PhysicalSize};

struct NoVideo;

impl VideoSink for NoVideo {
    fn present(&self, _frame: PresentedFrame) {}
}

fn open(win: &MainWindow, path: PathBuf) {
    let info = sharpcut_media::probe(&path).unwrap();
    let duration = info.duration.unwrap();
    on_event(
        win,
        &SessionEvent::ProjectState(ProjectInfo {
            explicit_path: None,
            clips: vec![MediaRef {
                id: ClipId(0),
                path,
                size: 0,
                mtime_unix_ms: 0,
                duration: Some(duration),
            }],
            needs_relink: false,
            audio_track: None,
            working_folder: None,
        }),
    );
    on_event(win, &SessionEvent::Player(Event::OpenStarted));
    on_event(
        win,
        &SessionEvent::Player(Event::Opened(vec![ClipSpan {
            index: 0,
            info,
            offset: Timestamp::new(0, Rational::new(1, 1_000_000)),
            duration,
        }])),
    );
}

fn drawn(win: &MainWindow, what: &str, ready: impl Fn(&AppState) -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !ready(&win.global::<AppState>()) {
        assert!(Instant::now() < end, "{what}");
        sleep(Duration::from_millis(20));
        previews::refresh(win);
    }
}

#[test]
fn lanes_and_hover_picture_follow_the_settings() {
    i_slint_backend_testing::init_no_event_loop();
    let fixture = generate(Kind::ClosedGop, Cont::Mp4);
    let cache = tempfile::tempdir().unwrap();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 700));
    win.show().unwrap();
    let app = tempfile::tempdir().unwrap();
    let handle = sharpcut_app::app::AppHandle::start(
        sharpcut_app::app::AppDirs {
            config: app.path().into(),
            data: app.path().into(),
        },
        Arc::new(NoVideo),
        Box::new(sharpcut_engine::audio::NullBackend::new()),
        Box::new(|_| {}),
    );
    sharpcut_app::bind::bind_all(&win, &handle);
    previews::start(&win, cache.path().into());
    open(&win, fixture.path.clone());
    mock_elapsed_time(Duration::from_millis(50));

    drawn(&win, "pictures and peaks", |s| {
        let w = s.get_waveform_image().size();
        s.get_film_tiles().row_count() > 5
            && w.width > 100
            && !s.get_hover_visible()
            // Written after the pictures are already there.
            && cache.path().read_dir().is_ok_and(|d| d.count() > 0)
    });

    // Over the ruler, not over the segment lanes.
    let strip = ElementHandle::find_by_accessible_label(&win, "Seek")
        .next()
        .unwrap()
        .absolute_position();
    for (y, shown) in [(8.0, true), (60.0, false)] {
        win.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(500.0, strip.y + y),
        });
        mock_elapsed_time(Duration::from_millis(50));
        let s = win.global::<AppState>();
        assert_eq!(s.get_hover_visible(), shown, "at {y}");
        if shown {
            assert!((s.get_hover_fraction() - 0.5).abs() < 0.01);
            assert!(s.get_hover_has_image());
            assert!(s.get_hover_time().starts_with("00:00:0"));
        }
        win.window().dispatch_event(WindowEvent::PointerExited);
        mock_elapsed_time(Duration::from_millis(50));
        assert!(!win.global::<AppState>().get_hover_visible());
    }

    on_event(
        &win,
        &SessionEvent::SettingsChanged(Settings {
            show_thumbnails: false,
            show_waveform: false,
            ..Settings::default()
        }),
    );
    let s = win.global::<AppState>();
    assert!(!s.get_thumbnails_on() && !s.get_waveform_on());
    assert_eq!(s.get_film_tiles().row_count(), 0);
    previews::stop();
}
