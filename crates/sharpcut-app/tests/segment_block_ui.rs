#[path = "../examples/support/mod.rs"]
mod support;

use i_slint_backend_testing::ElementHandle;
use sharpcut_app::{AppState, MainWindow, SegmentRect, Theme};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{Color, ComponentHandle, LogicalPosition, ModelRc, VecModel};
use std::cell::Cell;
use std::rc::Rc;

fn rects(count: i32, name: &str, first: i32) -> ModelRc<SegmentRect> {
    ModelRc::new(VecModel::from_iter((0..count).map(|i| SegmentRect {
        start: 0.1 + i as f32 * 0.02,
        end: 0.7 + i as f32 * 0.02,
        open: false,
        name: name.into(),
        number: first + i,
        index: i,
        lane: i,
        color: Color::from_rgb_u8(0xe0, 0x78, 0x3c),
        start_text: "a".into(),
        end_text: "b".into(),
        duration_text: "c".into(),
        selected: i == 1,
    })))
}

// One #[test] only: the platform can be installed once per process.
#[test]
fn dense_lanes_keep_labels_and_the_selection_outline_shows_over_the_tab() {
    support::install();
    let win = MainWindow::new().unwrap();
    win.show().unwrap();
    let window = support::last_window();
    let s = win.global::<AppState>();
    s.set_media_open(true);
    let (w, h) = (1000, 600);

    let selected = Rc::new(Cell::new(-1));
    let sink = selected.clone();
    s.on_select_segment(move |i| sink.set(i));

    // 4 lanes in the default 74px lane area give 18.5px rows.
    for lanes in [2, 4, 5, 8] {
        s.set_segment_rects(rects(lanes, "", 1));
        s.set_timeline_lanes(lanes);
        support::render_rgb(&window, w, h, 1.0);
        let labels = ElementHandle::find_by_element_id(&win, "SegmentBlock::number-label").count();
        let expected = if lanes == 2 { 0 } else { lanes as usize };
        assert_eq!(labels, expected, "{lanes} lanes");

        // Slint drops the text of a role-none element from the testing API, so what the
        // labels say is told apart by the pixels: names show up to 5 lanes, numbers at 8.
        let shot = |name: &str, first: i32| {
            s.set_segment_rects(rects(lanes, name, first));
            support::render_rgb(&window, w, h, 1.0).2
        };
        let plain = shot("", 1);
        assert_eq!(shot("Chorus", 1) != plain, lanes < 8, "{lanes} lanes, name");
        if lanes == 8 {
            assert!(shot("", 21) != plain, "numbers");
        }
        s.set_segment_rects(rects(lanes, "", 1));
        support::render_rgb(&window, w, h, 1.0);

        // The pointer is taken up to both edges of the drawn block.
        let block = ElementHandle::find_by_accessible_label(&win, "Segment 2, a - b")
            .next()
            .unwrap();
        let (p, size) = (block.absolute_position(), block.size());
        for y in [p.y + 0.25, p.y + size.height - 0.25] {
            selected.set(-1);
            let position = LogicalPosition::new(p.x + 200.0, y);
            let button = PointerEventButton::Left;
            window.dispatch_event(WindowEvent::PointerMoved { position });
            window.dispatch_event(WindowEvent::PointerPressed { position, button });
            window.dispatch_event(WindowEvent::PointerReleased { position, button });
            assert_eq!(selected.get(), 1, "{lanes} lanes, y {y}");
        }
    }

    for (scheme, dark, edge) in [
        (0, true, [255, 255, 255]),
        (1, true, [255, 255, 255]),
        (0, false, [5, 7, 10]),
        (1, false, [5, 7, 10]),
    ] {
        let theme = win.global::<Theme>();
        theme.set_scheme(scheme);
        theme.set_appearance(if dark { 2 } else { 1 });
        for lanes in [2, 4, 5] {
            s.set_segment_rects(rects(lanes, "", 1));
            s.set_timeline_lanes(lanes);
            let (pw, _, rgb) = support::render_rgb(&window, w, h, 1.0);
            let block = ElementHandle::find_by_accessible_label(&win, "Segment 2, a - b")
                .next()
                .unwrap();
            let p = block.absolute_position();
            let at = ((p.y.ceil() as u32 * pw + p.x as u32 + 20) * 3) as usize;
            assert_eq!(
                rgb[at..at + 3],
                edge,
                "scheme {scheme} dark {dark} lanes {lanes}"
            );
        }
    }
}
