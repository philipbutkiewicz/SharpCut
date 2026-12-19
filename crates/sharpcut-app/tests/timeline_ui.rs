use std::cell::RefCell;
use std::rc::Rc;

use sharpcut_app::{AppState, MainWindow, SegmentRect};
use slint::platform::{PointerEventButton, WindowEvent};
use slint::{Color, ComponentHandle, LogicalPosition, ModelRc, PhysicalSize, VecModel};

fn seek_y(win: &MainWindow) -> f32 {
    let strip = i_slint_backend_testing::ElementHandle::find_by_accessible_label(win, "Seek")
        .next()
        .unwrap();
    strip.absolute_position().y
}

#[derive(Debug, PartialEq)]
enum Call {
    Scrub(f32),
    ScrubEnd(f32),
    Select(f32),
}

#[test]
fn dragging_the_seek_strip_scrubs_then_ends_exactly() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
    let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
    let s = win.global::<AppState>();
    let c = calls.clone();
    s.on_scrub(move |f| c.borrow_mut().push(Call::Scrub(f)));
    let c = calls.clone();
    s.on_scrub_end(move |f| c.borrow_mut().push(Call::ScrubEnd(f)));
    let c = calls.clone();
    s.on_select_at(move |f| c.borrow_mut().push(Call::Select(f)));
    win.show().unwrap();

    let strip_y = seek_y(&win) + 10.0;
    let w = win.window();
    let at = |x: f32| LogicalPosition::new(x, strip_y);
    w.dispatch_event(WindowEvent::PointerMoved {
        position: at(100.0),
    });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: at(100.0),
        button: PointerEventButton::Left,
    });
    w.dispatch_event(WindowEvent::PointerMoved {
        position: at(500.0),
    });
    w.dispatch_event(WindowEvent::PointerMoved {
        position: at(900.0),
    });
    w.dispatch_event(WindowEvent::PointerReleased {
        position: at(900.0),
        button: PointerEventButton::Left,
    });

    let calls = calls.borrow();
    assert_eq!(
        *calls,
        vec![
            Call::Scrub(0.1),
            Call::Scrub(0.5),
            Call::Scrub(0.9),
            Call::ScrubEnd(0.9)
        ]
    );
}

#[test]
fn clicking_the_lane_selects_at_that_fraction() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
    let calls: Rc<RefCell<Vec<Call>>> = Rc::default();
    let s = win.global::<AppState>();
    let c = calls.clone();
    s.on_scrub(move |f| c.borrow_mut().push(Call::Scrub(f)));
    let c = calls.clone();
    s.on_scrub_end(move |f| c.borrow_mut().push(Call::ScrubEnd(f)));
    let c = calls.clone();
    s.on_select_at(move |f| c.borrow_mut().push(Call::Select(f)));
    win.show().unwrap();
    let y = seek_y(&win) + 10.0 + 34.0;
    let w = win.window();
    let p = LogicalPosition::new(250.0, y);
    w.dispatch_event(WindowEvent::PointerMoved { position: p });
    w.dispatch_event(WindowEvent::PointerPressed {
        position: p,
        button: PointerEventButton::Left,
    });
    w.dispatch_event(WindowEvent::PointerReleased {
        position: p,
        button: PointerEventButton::Left,
    });
    let calls = calls.borrow();
    assert_eq!(calls[0], Call::Scrub(0.25));
    assert!(calls.contains(&Call::ScrubEnd(0.25)));
    assert!(calls.contains(&Call::Select(0.25)));
}

fn rect(index: i32, lane: i32, start: f32, end: f32, name: &str, start_text: &str) -> SegmentRect {
    SegmentRect {
        start,
        end,
        open: false,
        name: name.into(),
        number: index + 1,
        index,
        lane,
        color: Color::from_rgb_u8(80, 140, 240),
        start_text: start_text.into(),
        end_text: "end".into(),
        duration_text: "dur".into(),
        selected: false,
    }
}

#[test]
fn clicking_an_overlapped_block_selects_that_segment_by_index() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
    let s = win.global::<AppState>();
    s.set_segment_rects(ModelRc::new(VecModel::from(vec![
        rect(0, 0, 0.1, 0.9, "", "a"),
        rect(1, 1, 0.2, 0.9, "", "b"),
    ])));
    s.set_timeline_lanes(2);
    let selected: Rc<RefCell<Vec<i32>>> = Rc::default();
    let sel_at: Rc<RefCell<Vec<f32>>> = Rc::default();
    let c = selected.clone();
    s.on_select_segment(move |i| c.borrow_mut().push(i));
    let c = sel_at.clone();
    s.on_select_at(move |f| c.borrow_mut().push(f));
    win.show().unwrap();

    let find = |label: &str| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&win, label)
            .next()
            .unwrap_or_else(|| panic!("{label}"))
    };
    let click_center = |label: &str, dx: f32| {
        let e = find(label);
        let (p, size) = (e.absolute_position(), e.size());
        let at = LogicalPosition::new(p.x + dx, p.y + size.height / 2.0);
        let w = win.window();
        w.dispatch_event(WindowEvent::PointerMoved { position: at });
        w.dispatch_event(WindowEvent::PointerPressed {
            position: at,
            button: PointerEventButton::Left,
        });
        w.dispatch_event(WindowEvent::PointerReleased {
            position: at,
            button: PointerEventButton::Left,
        });
    };
    let first = find("Segment 1, a - end");
    let second = find("Segment 2, b - end");
    assert!(second.absolute_position().y >= first.absolute_position().y + first.size().height);

    click_center("Segment 2, b - end", 300.0);
    click_center("Segment 1, a - end", 300.0);
    assert_eq!(*selected.borrow(), vec![1, 0]);
    assert!(sel_at.borrow().is_empty());
}

#[test]
fn named_segments_keep_their_name_in_the_accessible_label() {
    i_slint_backend_testing::init_no_event_loop();
    let win = MainWindow::new().unwrap();
    win.window().set_size(PhysicalSize::new(1000, 600));
    win.global::<AppState>()
        .set_segment_rects(ModelRc::new(VecModel::from(vec![rect(
            0, 0, 0.1, 0.5, "Intro", "a",
        )])));
    win.show().unwrap();
    assert!(
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&win, "Intro, a - end")
            .next()
            .is_some()
    );
}
