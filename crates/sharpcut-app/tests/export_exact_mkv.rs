//! Exact cut of an MKV through the real Session: the dialog must ask, then export.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use i_slint_backend_testing::{ElementHandle, mock_elapsed_time};
use sharpcut_app::app::{AppDirs, AppHandle};
use sharpcut_app::bind::{bind_all, export};
use sharpcut_app::{AppState, MainWindow};
use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::player::{PresentedFrame, VideoSink};
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{Cont, Kind, generate};
use slint::{ComponentHandle, Model, PhysicalSize};

struct NullSink;
impl VideoSink for NullSink {
    fn present(&self, _frame: PresentedFrame) {}
}

fn pump(
    win: &MainWindow,
    events: &Receiver<SessionEvent>,
    mut until: impl FnMut(&SessionEvent) -> bool,
) -> SessionEvent {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        mock_elapsed_time(Duration::from_millis(200));
        slint::platform::update_timers_and_animations();
        if let Ok(e) = events.recv_timeout(Duration::from_millis(20)) {
            export::on_event(win, &e);
            slint::platform::update_timers_and_animations();
            if until(&e) {
                return e;
            }
        }
        assert!(Instant::now() < deadline, "no answer from the session");
    }
}

fn click(win: &MainWindow, label: &str) {
    let hit = ElementHandle::find_by_accessible_label(win, label)
        .filter(|e| e.size().width > 0.0)
        .last()
        .unwrap_or_else(|| panic!("no {label:?}"));
    hit.invoke_accessible_default_action();
    slint::platform::update_timers_and_animations();
}

#[test]
fn exact_cut_of_an_mkv_asks_for_consent_and_exports() {
    i_slint_backend_testing::init_no_event_loop();
    for (kind, choice) in [
        (Kind::ClosedGop, "Re-encode start"),
        (Kind::BFrames, "Use keyframe"),
    ] {
        let win = MainWindow::new().unwrap();
        win.window().set_size(PhysicalSize::new(1200, 800));
        win.show().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let fixture = generate(kind, Cont::Mkv);
        let media = dir.path().join("clip.mkv");
        std::fs::copy(&fixture.path, &media).unwrap();
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let app = AppHandle::start(
            AppDirs {
                config: dir.path().join("cfg"),
                data: dir.path().join("data"),
            },
            Arc::new(NullSink),
            Box::new(NullBackend::new()),
            Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        );
        bind_all(&win, &app);
        app.send(UiCommand::OpenMedia(vec![media]));
        pump(&win, &events, |e| {
            matches!(e, SessionEvent::SegmentsChanged(..))
        });
        for (ms, command) in [(1500, UiCommand::InsertCut), (3500, UiCommand::SetEnd)] {
            app.send(UiCommand::Seek {
                target: Timestamp::new(ms, Rational::new(1, 1000)),
                scrub: false,
            });
            app.send(command);
            pump(&win, &events, |e| {
                matches!(e, SessionEvent::SegmentsChanged(..))
            });
        }

        let state = win.global::<AppState>();
        state.invoke_export();
        pump(&win, &events, |e| matches!(e, SessionEvent::ExportPlan(_)));
        state.set_export_cut_mode(1);
        state.invoke_export_changed();
        let plan = pump(&win, &events, |e| matches!(e, SessionEvent::ExportPlan(_)));
        let consent: Vec<_> = state.get_export_consent().iter().collect();
        assert_eq!(consent.len(), 1, "{kind:?}: {plan:?}");
        assert!(
            consent[0].segment.ends_with("h264 → libx264"),
            "{}",
            consent[0].segment
        );
        assert!(consent[0].detail.parse::<u32>().unwrap() > 0);

        click(&win, choice);
        pump(&win, &events, |e| matches!(e, SessionEvent::ExportPlan(_)));
        assert!(state.get_export_can_start(), "{kind:?}");
        state.invoke_export_start();
        let done = pump(&win, &events, |e| matches!(e, SessionEvent::ExportDone(..)));
        let SessionEvent::ExportDone(_, report) = done else {
            unreachable!()
        };
        assert!(report.error.is_none() && !report.cancelled, "{report:?}");
        assert!(report.outputs[0].path.exists());
        app.shutdown();
    }
}
