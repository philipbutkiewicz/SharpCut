#![allow(dead_code)]

use sharpcut_app::settings_model::{DialogModel, Texts};
use sharpcut_app::{
    AppState, AudioTrackRow, BannerRow, ClipMarkRow, MainWindow, NoticeRow, PromptChoiceRow,
    SegmentDetail, SegmentListRow, SegmentRect, ShortcutRow, TimeLabel,
};
use sharpcut_engine::audio::{BitDepth, DeviceFormat, DeviceInfo};
use sharpcut_engine::settings::Settings;
use slint::{Color, ComponentHandle, ModelRc, SharedString, VecModel};

fn model<T: Clone + 'static>(v: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(v))
}

fn strs(v: &[&str]) -> ModelRc<SharedString> {
    model(v.iter().map(|s| SharedString::from(*s)).collect())
}

const COLORS: [(u8, u8, u8); 4] = [
    (0x4f, 0x8f, 0xf7),
    (0xe0, 0x78, 0x3c),
    (0x5f, 0xbf, 0x7f),
    (0xc5, 0x65, 0xd8),
];

fn color(i: usize) -> Color {
    let (r, g, b) = COLORS[i % COLORS.len()];
    Color::from_rgb_u8(r, g, b)
}

struct Seg {
    name: &'static str,
    start: f32,
    end: f32,
    open: bool,
}

fn seg(name: &'static str, start: f32, end: f32) -> Seg {
    Seg {
        name,
        start,
        end,
        open: false,
    }
}

fn scenario_segments(opts: &Options) -> (Vec<Seg>, f32, i32) {
    match opts.scenario.as_str() {
        "overlap" => (vec![seg("", 2.267, 60.0), seg("", 4.6, 60.0)], 60.0, 1),
        "chain" => (
            vec![
                seg("", 5.0, 60.0),
                seg("Chorus", 20.0, 100.0),
                seg("", 50.0, 110.0),
                seg("Outro", 120.0, 200.0),
            ],
            250.0,
            1,
        ),
        "unnamed" | "renameunnamed" => (
            vec![
                seg("", 0.0, 12.4),
                seg("", 25.0, 100.0),
                seg("Dinner", 111.0, 163.0),
                seg("   ", 182.0, 250.0),
            ],
            250.0,
            1,
        ),
        "stacked" | "stacked8" => (
            (0..if opts.scenario == "stacked8" { 8 } else { 5 })
                .map(|i| seg("", 10.0 + i as f32 * 12.0, 150.0 + i as f32 * 12.0))
                .collect(),
            250.0,
            1,
        ),
        "narrow" => (
            vec![
                seg("Intro", 0.0, 3.0),
                seg("", 3.0, 8.0),
                seg("Verse one", 8.0, 12.5),
                seg("", 12.5, 14.0),
                seg("Bridge", 14.0, 60.0),
                seg("", 60.0, 62.0),
                seg("Tiny", 62.0, 63.0),
                seg("Finale", 63.0, 250.0),
            ],
            250.0,
            1,
        ),
        _ => (segments(opts.long_names), 250.0, 1),
    }
}

fn segments(long_names: bool) -> Vec<Seg> {
    vec![
        Seg {
            name: "Intro",
            start: 0.0,
            end: 12.4,
            open: false,
        },
        Seg {
            name: "Beach arrival",
            start: 25.0,
            end: 100.0,
            open: false,
        },
        Seg {
            name: if long_names {
                "A very long segment name that has to be shortened to fit the lane and the list"
            } else {
                "Dinner"
            },
            start: 111.0,
            end: 163.0,
            open: false,
        },
        Seg {
            name: "Fireworks",
            start: 182.0,
            end: 250.0,
            open: true,
        },
    ]
}

fn clock(t: f32) -> String {
    let ms = (t * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

fn short(t: f32) -> String {
    format!("{}:{:02}", (t / 60.0) as u32, (t as u32) % 60)
}

pub struct Options {
    pub scenario: String,
    pub long_names: bool,
    pub many: bool,
}

pub fn populate_main(win: &MainWindow, opts: &Options) {
    let s = win.global::<AppState>();
    let (mut segs, total, selected) = scenario_segments(opts);
    if opts.many {
        for i in 0..14 {
            segs.push(Seg {
                name: "Extra",
                start: 3.0 + i as f32 * 0.5,
                end: 3.3 + i as f32 * 0.5,
                open: false,
            });
        }
    }
    s.set_media_open(true);
    s.set_playing(true);
    s.set_project_title("holiday-2024.mp4".into());
    s.set_position_text(clock(83.456).into());
    s.set_duration_text(clock(total).into());
    s.set_position_fraction(83.456 / total);
    s.set_volume(0.7);
    s.set_can_undo(true);
    s.set_selected_segment(selected);
    s.set_audio_tracks(model(vec![
        AudioTrackRow {
            index: 0,
            channels: 2,
            sample_rate_khz: "48".into(),
            language: "eng".into(),
            is_default: true,
        },
        AudioTrackRow {
            index: 1,
            channels: 6,
            sample_rate_khz: "44.1".into(),
            language: "pol".into(),
            is_default: false,
        },
    ]));
    let step = if total > 100.0 { 20.0 } else { 5.0 };
    s.set_timeline_ticks(model((0..100).map(|i| i as f32 * 0.0097).collect()));
    let one_clip = matches!(
        opts.scenario.as_str(),
        "overlap" | "chain" | "unnamed" | "narrow" | "stacked" | "stacked8"
    );
    s.set_clip_marks(model(if one_clip {
        Vec::new()
    } else {
        vec![
            ClipMarkRow {
                x: 0.0,
                name: "holiday-2024.mp4".into(),
            },
            ClipMarkRow {
                x: 0.64,
                name: "holiday-2024-part-two.mp4".into(),
            },
        ]
    }));
    s.set_timeline_time_labels(model(
        (0..)
            .map(|i| i as f32 * step)
            .take_while(|t| *t < total)
            .map(|t| TimeLabel {
                x: t / total,
                text: short(t).into(),
            })
            .collect(),
    ));
    let spans: Vec<(f32, f32)> = segs
        .iter()
        .map(|g| (g.start / total, g.end / total))
        .collect();
    let lanes = sharpcut_app::timeline_model::pack_lanes(&spans);
    s.set_timeline_lanes(lanes.iter().max().map_or(1, |m| *m as i32 + 1));
    let (sel_name, sel_number) =
        sharpcut_app::timeline_model::display_name(segs[selected as usize].name, selected as usize);
    s.set_selection_name(sel_name.into());
    s.set_selection_number(sel_number);
    s.set_segment_rects(model(
        segs.iter()
            .enumerate()
            .map(|(i, g)| SegmentRect {
                start: g.start / total,
                end: g.end / total,
                open: g.open,
                name: sharpcut_app::timeline_model::display_name(g.name, i)
                    .0
                    .into(),
                number: i as i32 + 1,
                index: i as i32,
                lane: lanes[i] as i32,
                color: color(i),
                start_text: clock(g.start).into(),
                end_text: clock(g.end).into(),
                duration_text: short(g.end - g.start).into(),
                selected: i as i32 == selected,
            })
            .collect(),
    ));
    s.set_segment_list(model(
        segs.iter()
            .enumerate()
            .map(|(i, g)| SegmentListRow {
                name: sharpcut_app::timeline_model::display_name(g.name, i)
                    .0
                    .into(),
                number: i as i32 + 1,
                start_text: clock(g.start).into(),
                end_text: if g.open {
                    "...".into()
                } else {
                    clock(g.end).into()
                },
                color: color(i),
            })
            .collect(),
    ));
    let size = |t: f32| format!("~{:.0} MB", t * 2.0);
    s.set_segment_details(model(
        segs.iter()
            .map(|g| SegmentDetail {
                duration_text: clock(g.end - g.start).into(),
                size_text: size(g.end - g.start).into(),
            })
            .collect(),
    ));
    let all: f32 = segs.iter().map(|g| g.end - g.start).sum();
    s.set_segments_total_duration(clock(all).into());
    s.set_segments_total_size(size(all).into());
    let sel = &segs[selected as usize];
    s.set_selection_label(
        format!(
            "{} - {} ({})",
            clock(sel.start),
            clock(sel.end),
            clock(sel.end - sel.start)
        )
        .into(),
    );
    if opts.scenario == "banner" {
        s.set_banners(model(vec![BannerRow {
            kind: 0,
            name: "holiday-2024.mp4".into(),
        }]));
    }
    s.set_video_frame(scene(1280, 720));
    keymap(win);
    s.set_recent_projects(strs(&["holiday-2024.sharpcut", "wedding.sharpcut"]));
}

pub fn populate_empty(win: &MainWindow) {
    let s = win.global::<AppState>();
    s.set_media_open(false);
}

fn keymap(win: &MainWindow) {
    use sharpcut_app::shortcuts::{ACTIONS, Keymap};
    let keymap = Keymap::defaults();
    let s = win.global::<AppState>();
    s.set_menu_keys(model(keymap.menu_keys()));
    s.set_shortcut_rows(model(
        ACTIONS
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                Some(ShortcutRow {
                    action: a.id.into(),
                    keys: keymap.combo(i)?.display(cfg!(target_os = "macos")).into(),
                })
            })
            .collect(),
    ));
}

fn scene(w: u32, h: u32) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    let mix = |a: [u8; 3], b: [u8; 3], t: f32| {
        [0, 1, 2].map(|i| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t.clamp(0.0, 1.0)) as u8)
    };
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % w) as f32 / w as f32;
        let y = (i as u32 / w) as f32 / h as f32;
        let sun = ((x - 0.7).powi(2) * 3.16 + (y - 0.42).powi(2)).sqrt();
        let shore = 0.74 + 0.04 * (x * 7.0).sin();
        let c = if y < 0.55 {
            let sky = mix([52, 84, 140], [244, 166, 112], y / 0.55);
            mix([255, 226, 160], sky, (sun - 0.09) * 14.0)
        } else if y < shore {
            let ripple = ((y * 400.0).sin() + (x * 90.0 + y * 700.0).sin() - 0.6).max(0.0);
            let glint = ripple * (1.0 - (x - 0.7).abs() * 9.0).max(0.0);
            mix(
                mix([46, 92, 128], [22, 58, 92], (y - 0.55) * 5.0),
                [250, 196, 130],
                glint,
            )
        } else {
            mix([214, 172, 122], [138, 104, 76], (y - shore) * 3.5)
        };
        *p = slint::Rgba8Pixel {
            r: c[0],
            g: c[1],
            b: c[2],
            a: 255,
        };
    }
    slint::Image::from_rgba8(buf)
}

fn waveform(w: u32, h: u32) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let x = (i as u32 % w) as f32;
        let y = (i as u32 / w) as f32 / h as f32 - 0.5;
        let level =
            ((x / 37.0).sin() * (x / 11.0).sin()).abs() * 0.7 + (x * 1.7).sin().abs() * 0.25;
        let a = if y.abs() * 2.0 <= level.max(0.06) {
            255
        } else {
            0
        };
        *p = slint::Rgba8Pixel {
            r: 120,
            g: 160,
            b: 210,
            a,
        };
    }
    slint::Image::from_rgba8(buf)
}

fn test_pattern(w: u32, h: u32) -> slint::Image {
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    for (i, p) in buf.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let edge = x == 0 || y == 0 || x == w - 1 || y == h - 1;
        let diag = x * h / w == y;
        let checker = (x / 4 + y / 4) % 2 == 0;
        let (r, g, b) = if edge {
            (255, 255, 255)
        } else if diag {
            (255, 80, 80)
        } else if checker {
            (60, 90, 160)
        } else {
            (30, 40, 70)
        };
        *p = slint::Rgba8Pixel { r, g, b, a: 255 };
    }
    slint::Image::from_rgba8(buf)
}

fn vision(win: &MainWindow, name: &str) {
    use sharpcut_app::{BoxRow, DownloadRow, ModelRow, ModelsState, ObjectsRow, ObjectsState};
    let detect = win.global::<ObjectsState>();
    detect.set_models(strs(&["YOLOX-Nano COCO 0.1.1"]));
    detect.set_can_start(true);
    let names = [
        "person",
        "bicycle",
        "car",
        "motorcycle",
        "airplane",
        "bus",
        "train",
        "truck",
        "boat",
        "traffic light",
        "fire hydrant",
        "stop sign",
        "parking meter",
        "bench",
        "bird",
        "cat",
        "dog",
        "horse",
        "sheep",
        "cow",
    ];
    detect.set_classes(model(
        names
            .iter()
            .enumerate()
            .map(|(i, n)| sharpcut_app::ClassRow {
                index: i as i32,
                name: (*n).into(),
                on: i == 0 || i == 16,
            })
            .collect(),
    ));
    detect.set_class_total(80);
    detect.set_class_chosen(2);
    let found = |time: &str, label: &str, score| ObjectsRow {
        time: time.into(),
        label: label.into(),
        score,
    };
    detect.set_results(model(vec![
        found("00:00:04.000", "dog", 87),
        found("00:01:12.000", "bicycle", 77),
    ]));
    detect.set_status(1);
    detect.set_provider("CoreML".into());
    let boxed = |x, y, w, h, label: &str, score| BoxRow {
        x,
        y,
        w,
        h,
        label: label.into(),
        score,
    };
    detect.set_boxes(model(vec![
        boxed(0.14, 0.62, 0.16, 0.28, "dog", 87),
        boxed(0.42, 0.58, 0.2, 0.32, "bicycle", 77),
    ]));
    if name == "boxes" {
        return;
    }
    win.global::<AppState>().set_tool_dialog_open(true);
    if name == "detect" {
        detect.set_shown(true);
        return;
    }
    let models = win.global::<ModelsState>();
    models.set_rows(model(vec![ModelRow {
        id: "yolox-nano-coco-0-1-1".into(),
        name: "YOLOX-Nano COCO".into(),
        version: "0.1.1".into(),
        readable: true,
        classes: 80,
        size: "3.7 MB".into(),
        check: 1,
        details: "YOLOX · 416×416 · BGR".into(),
        class_names: "person, bicycle, car".into(),
        folder: "/Users/someone/models/yolox-nano-coco-0-1-1/model.onnx".into(),
    }]));
    let download = |name: &str, size: &str, installed, finds| DownloadRow {
        name: name.into(),
        size: size.into(),
        installed,
        finds,
    };
    models.set_downloads(model(vec![
        download("YOLOX-Nano COCO", "3.7 MB", true, 0),
        download("YOLOX-Tiny COCO", "20.2 MB", false, 0),
        download("YOLOX-S COCO", "35.9 MB", false, 0),
        download("YOLOX-M COCO", "101.3 MB", false, 0),
        download("YOLOX-L COCO", "216.7 MB", false, 0),
        download("YOLOX-X COCO", "396.1 MB", false, 0),
        download("NudeNet 320n", "10.6 MB", false, 1),
        download("UltraFace RFB-640", "1.6 MB", false, 2),
    ]));
    if name == "models-advanced" {
        win.global::<sharpcut_app::ViewsState>().set_models(true);
    }
    if name == "models-download" {
        models.set_view(1);
    }
    if name == "models-edit" {
        win.global::<sharpcut_app::ViewsState>().set_models(true);
        models.set_form_name("Road signs".into());
        models.set_form_version("2".into());
        models.set_form_classes("stop, yield, speed limit".into());
        models.set_form_layout(4);
        models.set_form_resize(1);
        models.set_form_channels(1);
        models.set_form_range(1);
        models.set_form_mean("0.485, 0.456, 0.406".into());
        models.set_form_std("0.229, 0.224, 0.225".into());
        models.set_form_confidence("50".into());
        models.set_form_overlap("45".into());
        models.set_form_scores(2);
        models.set_form_background(2);
        models.set_form_normalized(true);
        models.set_form_inputs("images 1×3×640×640 float32".into());
        models.set_form_outputs("logits 1×300×4 float32\npred_boxes 1×300×4 float32".into());
        models.set_can_test(true);
        models.set_test_status(2);
        models.set_test_image(scene(320, 180));
        models.set_test_boxes(model(vec![
            BoxRow {
                x: 0.1,
                y: 0.2,
                w: 0.25,
                h: 0.6,
                label: "stop".into(),
                score: 91,
            },
            BoxRow {
                x: 0.55,
                y: 0.3,
                w: 0.3,
                h: 0.4,
                label: "speed limit".into(),
                score: 64,
            },
        ]));
        models.set_form_width("640".into());
        models.set_form_height("640".into());
        models.set_form_pad("114".into());
        models.set_form_id("road-signs-2".into());
        models.set_view(2);
    }
    models.set_shown(true);
}

fn inputs(win: &MainWindow) {
    use sharpcut_app::{InputRow, InputsState};
    let row = |id, name: &str, info: [&str; 4], subtitles| InputRow {
        id,
        name: name.into(),
        duration: info[0].into(),
        size: info[1].into(),
        video: info[2].into(),
        audio: info[3].into(),
        subtitles,
        state: 1,
        ..Default::default()
    };
    let i = win.global::<InputsState>();
    i.set_rows(model(vec![
        row(
            1,
            "intro.mp4",
            ["00:00:12", "1920x1080", "h264 30 fps", "aac 2ch"],
            0,
        ),
        row(
            2,
            "wedding-ceremony-camera-two-final.mkv",
            ["01:42:07", "3840x2160", "hevc 23.98 fps HDR", "opus 6ch"],
            2,
        ),
        InputRow {
            issue: "Different frame rate".into(),
            ..row(
                3,
                "outro.mov",
                ["00:00:31", "1280x720", "prores 25 fps", "pcm_s16le 2ch"],
                0,
            )
        },
    ]));
}

fn turned(image: &slint::Image, half: bool) -> slint::Image {
    let from = image.to_rgba8().unwrap();
    let (w, h) = (from.width() as usize, from.height() as usize);
    let (tw, th) = if half { (w, h) } else { (h, w) };
    let mut to = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(tw as u32, th as u32);
    for (i, p) in to.make_mut_slice().iter_mut().enumerate() {
        let (x, y) = (i % tw, i / tw);
        let at = if half {
            w * h - 1 - i
        } else {
            (h - 1 - x) * w + y
        };
        *p = from.as_slice()[at];
    }
    slint::Image::from_rgba8(to)
}

fn transform(win: &MainWindow, name: &str) -> bool {
    use sharpcut_app::{InputsState, TransformState};
    let t = win.global::<TransformState>();
    let kind = match name.split('-').next() {
        Some("rotate") => 0,
        Some("crop") => 1,
        Some("resize") => 2,
        _ => return false,
    };
    inputs(win);
    let i = win.global::<InputsState>();
    i.set_selectable(true);
    i.set_selected(1);
    let all = "intro.mp4, wedding-ceremony-camera-two-final.mkv, outro.mov";
    let template = ["rotated", "cropped", "resized"][kind as usize];
    t.set_kind(kind);
    t.set_template(format!("${{FILENAME}}-{template}${{EXT}}").into());
    t.set_template_default(t.get_template());
    t.set_first_output(format!("intro-{template}.mp4").into());
    t.set_last_output(format!("outro-{template}.mov").into());
    t.set_picture(scene(1280, 720));
    t.set_has_picture(true);
    t.set_shown_width(1920);
    t.set_shown_height(1080);
    let result = |w, h| {
        t.set_result_width(w);
        t.set_result_height(h);
    };
    let cut = |side: [i32; 4]| {
        t.set_cut_left(side[0]);
        t.set_cut_right(side[1]);
        t.set_cut_top(side[2]);
        t.set_cut_bottom(side[3]);
        t.set_left_text(side[0].to_string().into());
        t.set_right_text(side[1].to_string().into());
        t.set_top_text(side[2].to_string().into());
        t.set_bottom_text(side[3].to_string().into());
        result(1920 - side[0] - side[1], 1080 - side[2] - side[3]);
    };
    t.set_can_start(true);
    match name {
        "rotate" => {
            t.set_picture(turned(&scene(1280, 720), false));
            result(1080, 1920);
        }
        "rotate-half" => {
            t.set_picture(turned(&scene(1280, 720), true));
            t.set_turn(1);
            result(1920, 1080);
        }
        "rotate-reencode" => {
            t.set_picture(turned(&scene(1280, 720), false));
            t.set_method(1);
            t.set_reencoded_names(all.into());
            result(1080, 1920);
        }
        "rotate-never" => {
            t.set_picture(turned(&scene(1280, 720), false));
            t.set_lossless_possible(false);
            t.set_reencoded_names(all.into());
            result(1080, 1920);
        }
        "crop" => {
            cut([0; 4]);
            t.set_hides_edges(true);
            t.set_can_start(false);
        }
        "crop-mixed" => {
            cut([240, 380, 120, 60]);
            t.set_hides_edges(true);
            t.set_reencoded_names("outro.mov".into());
        }
        "crop-right-bottom" => {
            cut([420, 420, 0, 0]);
            t.set_shape(4);
            t.set_lossless_possible(false);
            t.set_right_bottom_possible(true);
            t.set_reencoded_names(all.into());
            t.set_reencoded_more(12);
        }
        "crop-tall" => {
            t.set_picture(scene(720, 1280));
            t.set_shown_width(1080);
            t.set_shown_height(1920);
            cut([0, 0, 420, 420]);
            result(1080, 1080);
            t.set_shape(4);
            t.set_hides_edges(true);
        }
        "crop-unread" => {
            cut([0; 4]);
            t.set_has_picture(false);
            t.set_unreadable(true);
        }
        "crop-invalid" => {
            cut([100, 0, 0, 0]);
            t.set_left_text("4000".into());
            t.set_bad_side(0);
        }
        "resize" => {
            result(1280, 720);
            t.set_size(3);
            t.set_reencoded_names(all.into());
        }
        "resize-custom" => {
            result(1000, 1000);
            t.set_size(6);
            t.set_aspect_lock(false);
            t.set_width_text("1000".into());
            t.set_height_text("1000".into());
            t.set_reencoded_names(all.into());
        }
        "resize-percent" => {
            result(960, 540);
            t.set_size(5);
            t.set_reencoded_names(all.into());
        }
        _ => return false,
    }
    t.set_reencodes(!t.get_reencoded_names().is_empty());
    t.set_quality_counts(t.get_reencodes());
    t.set_shown_method(if t.get_lossless_possible() {
        t.get_method()
    } else {
        1
    });
    t.set_codec_blocks(true);
    t.set_shown(true);
    win.global::<AppState>().set_tool_dialog_open(true);
    true
}

pub fn open_dialog(win: &MainWindow, name: &str) {
    let s = win.global::<AppState>();
    s.set_app_version(env!("CARGO_PKG_VERSION").into());
    if tool(win, name) || transform(win, name) {
        return;
    }
    if name == "recovery" {
        s.set_recovery_name("holiday-2024".into());
        s.set_recovery_time("2024-07-14 18:05".into());
        s.set_recovery_question(true);
        return;
    }
    if name == "toasts" {
        use sharpcut_engine::MessageKey as K;
        let rows = [
            (K::PlayerHwFallback, false, ""),
            (K::EditNothingSelected, true, ""),
            (K::SessionAutosaveFailed, true, ""),
            (
                K::CaptureSaved {
                    name: "holiday-2024-00-01-23.456.png".into(),
                },
                false,
                "/clips/holiday-2024-00-01-23.456.png",
            ),
        ];
        s.set_toasts(model(
            rows.iter()
                .enumerate()
                .map(|(i, (k, error, reveal))| sharpcut_app::ToastRow {
                    id: i as i32,
                    text: sharpcut_app::message_text::message_text(k),
                    error: *error,
                    reveal: (*reveal).into(),
                })
                .collect(),
        ));
        return;
    }
    if name.starts_with("clips") {
        let names = [
            "holiday-2024.mp4",
            "a.mp4",
            "wedding-ceremony-camera-two.mkv",
        ];
        let starts = [
            0.0, 0.2, 0.215, 0.23, 0.3, 0.34, 0.6, 0.63, 0.645, 0.66, 0.9, 0.97,
        ];
        s.set_clip_marks(model(
            starts
                .iter()
                .enumerate()
                .map(|(i, &x)| ClipMarkRow {
                    x,
                    name: names[i % names.len()].into(),
                })
                .collect(),
        ));
        s.set_thumbnails_on(true);
        s.set_waveform_on(true);
        let picture = scene(64, 36);
        s.set_film_tile_width(0.047);
        s.set_film_tiles(model(
            (0..22)
                .map(|i| sharpcut_app::FilmTile {
                    x: i as f32 * 0.047,
                    picture: picture.clone(),
                })
                .collect(),
        ));
        s.set_waveform_image(waveform(1440, 30));
        s.set_segments_collapsed(name.ends_with("-collapsed"));
        s.set_timeline_collapsed(name.ends_with("-collapsed"));
        return;
    }
    if let Some(mode) = name.strip_prefix("scale-") {
        let (fit, smooth) = match mode {
            "fit" => (0, true),
            "fill" => (1, true),
            "original" => (2, true),
            "stretch" => (3, true),
            "nearest" => (0, false),
            _ => (0, true),
        };
        s.set_video_frame(test_pattern(64, 36));
        s.set_video_fit(fit);
        s.set_video_smooth(smooth);
        return;
    }
    let tab = match name {
        "settings-video" => 1,
        "settings-audio" => 2,
        "settings-shortcuts" => 3,
        "settings-export" => 4,
        _ => 0,
    };
    let name = if name.starts_with("settings") {
        "settings"
    } else {
        name
    };
    match name {
        "rename" => {
            s.set_segment_dialog_text("Beach arrival".into());
            s.set_segment_dialog(1);
        }
        "renameunnamed" => {
            s.set_segment_dialog_text("".into());
            s.set_segment_dialog_number(2);
            s.set_segment_dialog(1);
        }
        "typed" => {
            s.set_segment_dialog_text("00:00:25.000".into());
            s.set_segment_dialog(2);
        }
        "split-every" | "split-every-busy" => {
            s.on_split_every_count(|_, _| 4);
            s.set_segment_dialog_text("60".into());
            s.set_split_every_busy(name == "split-every-busy");
            s.set_segment_dialog(5);
        }
        "shortcuts" => {
            s.set_info_dialog(1);
        }
        "about" => s.set_info_dialog(2),
        "update" => {
            sharpcut_app::bind::update::bind_update(win);
            let release = sharpcut_engine::update::Release {
                version: "2.1.0".into(),
                notes: "- New: first change\n- Bug fix: second change".into(),
                page: String::new(),
            };
            sharpcut_app::bind::update::show_result(win, true, Ok(Some(release)));
        }
        "licenses" => {
            sharpcut_app::bind::update::bind_update(win);
            s.invoke_show_licenses();
        }
        "detect" | "models" | "models-advanced" | "models-download" | "models-edit" | "boxes" => {
            vision(win, name)
        }
        "train-label" | "train-setup" | "train-run" => training(win, name, scene(1280, 720)),
        "train-install" | "train-installed" | "train-done" | "train-confirm" | "train-advanced" => {
            training(win, name, scene(1280, 720))
        }
        "prompt" => {
            s.set_prompt_count(2);
            s.set_prompt_choices(model(vec![
                PromptChoiceRow {
                    kind: 0,
                    enabled: true,
                },
                PromptChoiceRow {
                    kind: 3,
                    enabled: true,
                },
                PromptChoiceRow {
                    kind: 4,
                    enabled: false,
                },
            ]));
            s.set_prompt_visible(true);
        }
        "notices" => {
            s.set_converted_path("/Users/someone/Movies/holiday-2024.converted.sharpcut".into());
            s.set_notices(model(vec![
                NoticeRow { kind: 0, number: 3 },
                NoticeRow { kind: 1, number: 5 },
            ]));
            s.set_notices_visible(true);
        }
        "settings" => {
            let t = Texts {
                system_default: s.get_settings_system_default_text().into(),
                not_connected: s.get_settings_not_connected_text().into(),
                float_depth: s.get_settings_float_depth_text().into(),
            };
            let dev = |name: &str, default: bool| DeviceInfo {
                name: name.into(),
                is_default: default,
                current: Some(DeviceFormat {
                    rate: 48_000,
                    depth: BitDepth::I24,
                }),
                formats: [44_100, 48_000, 96_000]
                    .into_iter()
                    .flat_map(|rate| {
                        [BitDepth::I16, BitDepth::I24].map(|depth| DeviceFormat { rate, depth })
                    })
                    .collect(),
            };
            let mut stored = Settings::default();
            stored.audio.device = Some("External Headphones".into());
            stored.audio.sample_rate = Some(48_000);
            stored.audio.bit_depth = Some(BitDepth::I24);
            stored.audio.exclusive = true;
            let m = DialogModel::new(
                vec![
                    dev("MacBook Pro Speakers", true),
                    dev("External Headphones", false),
                ],
                &stored,
            );
            let list = |v: Vec<String>| model(v.into_iter().map(SharedString::from).collect());
            s.set_settings_language_options(list(DialogModel::language_labels(&t)));
            s.set_settings_language_index(0);
            s.set_settings_devices(list(m.device_labels(&t)));
            s.set_settings_exclusive(m.exclusive);
            s.set_settings_rates(list(m.rate_labels(&t)));
            s.set_settings_depths(list(m.depth_labels(&t)));
            s.set_settings_device_index(m.device_index() as i32);
            s.set_settings_rate_index(m.rate_index() as i32);
            s.set_settings_depth_index(m.depth_index() as i32);
            s.set_settings_can_reload(true);
            s.set_settings_wheel_options(list(m.wheel_step_labels()));
            s.set_settings_wheel_index(m.wheel_step_index() as i32);
            s.set_settings_wheel_reverse(m.wheel_reverse);
            s.set_settings_cache_options(list(
                m.cache_choices()
                    .into_iter()
                    .map(|(p, size, held)| s.invoke_cache_label(p as i32, size.into(), held).into())
                    .collect(),
            ));
            s.set_settings_cache_index(m.cache_index() as i32);
            s.set_settings_cache_folder("/Volumes/Crucial X8/Video cache".into());
            s.set_settings_cache_folder_missing(true);
            s.set_settings_cache_used(m.cache_used().into());
            let vt = sharpcut_app::settings_model::VideoTexts {
                fit: s.get_settings_fit_text().into(),
                fill: s.get_settings_fill_text().into(),
                original: s.get_settings_original_text().into(),
                stretch: s.get_settings_stretch_text().into(),
                linear: s.get_settings_linear_text().into(),
                nearest: s.get_settings_nearest_text().into(),
                automatic: s.get_settings_automatic_text().into(),
            };
            s.set_settings_export_template_cut("${FILENAME}-${SEG_NUM}${EXT}".into());
            s.set_settings_export_template_cut_default("${FILENAME}-${SEG_NUM}${EXT}".into());
            s.set_settings_export_template_cut_preview_first("holiday-2024-01.mp4".into());
            s.set_settings_export_template_merged("${FILENAME}-merged${EXT}".into());
            s.set_settings_export_template_merged_default("${FILENAME}-merged${EXT}".into());
            s.set_settings_export_template_merged_preview_first("holiday-2024-merged.mp4".into());
            s.set_settings_scaling_options(list(DialogModel::scaling_labels(&vt)));
            s.set_settings_filter_options(list(DialogModel::filtering_labels(&vt)));
            s.set_settings_renderer_options(list(DialogModel::renderer_labels(&vt)));
            if tab == 3 {
                sharpcut_app::bind::shortcuts_settings::open(win);
            }
            s.set_settings_tab(tab);
            s.set_settings_open(true);
        }
        "opening" => {
            s.set_opening_percent(40);
            s.set_opening_cancellable(true);
            s.set_opening_shown(true);
        }
        "connecting" => s.set_connecting_shown(true),
        "relink" => s.set_relink_question(1),
        "training-quit" => {
            training(win, "train-run", scene(1280, 720));
            win.global::<sharpcut_app::TrainingState>()
                .set_quit_question(true);
        }
        "toasts-over-settings" => {
            open_dialog(win, "settings");
            open_dialog(win, "toasts");
        }
        "jobs" => {
            use sharpcut_app::{JobRow, JobsState};
            s.set_jobs_collapsed(false);
            let job = |id, title: &str, state, stage, progress| JobRow {
                id,
                title: title.into(),
                state,
                stage,
                progress,
                can_reveal: state == 2,
                can_retry: state == 3,
                ..Default::default()
            };
            let j = win.global::<JobsState>();
            j.set_rows(model(vec![
                JobRow {
                    detail: "412 MB / 1.2 GB, 8.4 MB/s".into(),
                    ..job(5, "wedding-ceremony-full-length.mkv", 1, 1, 0.34)
                },
                job(1, "Transcode wedding-ceremony.mkv", 1, 3, 0.62),
                job(2, "Merge intro.mp4", 0, 0, 0.0),
                job(3, "Export holiday-2024.mp4", 2, 4, 1.0),
                JobRow {
                    error: "Not enough disk space".into(),
                    ..job(4, "Remux outro.mov", 3, 2, 0.3)
                },
            ]));
            j.set_active(2);
            j.set_has_finished(true);
        }
        "markers" => {
            s.set_jobs_collapsed(false);
            let m = win.global::<sharpcut_app::MarkersState>();
            m.set_rows(model(
                (0..6)
                    .map(|i| sharpcut_app::MarkerRow {
                        index: i,
                        kind: i % 5,
                        label: "".into(),
                        time: format!(
                            "{} - {}",
                            clock(12.0 + i as f32 * 31.5),
                            clock(14.5 + i as f32 * 31.5)
                        )
                        .into(),
                        confidence: "80%".into(),
                    })
                    .collect(),
            ));
            m.set_shown(true);
        }
        "discard" => {
            s.set_info_dialog(2);
            s.set_discard_question(true);
        }
        _ => {}
    }
}

fn tool(win: &MainWindow, name: &str) -> bool {
    use sharpcut_app::{BatchState, ChaptersState, MergeState, RemuxState, TranscodeState};
    let s = win.global::<AppState>();
    let tools = || s.set_tool_dialog_open(true);
    match name {
        "export" | "export-fallback" => {
            if name == "export-fallback" {
                s.set_export_warnings(strs(&["AVI cannot hold these streams, using MKV"]));
            }
            s.set_export_template("${FILENAME}-${SEG_NUM}${EXT}".into());
            s.set_export_template_default("${FILENAME}-${SEG_NUM}${EXT}".into());
            let ext = if name == "export" { "mp4" } else { "mkv" };
            s.set_export_preview_first(format!("holiday-2024-01.{ext}").into());
            s.set_export_preview_last(format!("holiday-2024-04.{ext}").into());
            s.set_export_can_start(true);
            s.set_export_open(true);
        }
        "export-running" => {
            s.set_export_progress(0.4);
            s.set_export_progress_text("2 / 4".into());
            s.set_export_progress_open(true);
        }
        "export-done" => {
            s.set_export_done(true);
            s.set_export_summary("4 files exported".into());
            s.set_export_can_reveal(true);
            s.set_export_progress_open(true);
            open_dialog(win, "toasts");
        }
        "export-delete" => {
            tool(win, "export");
            s.set_export_after(2);
        }
        "batch-delete" => {
            tool(win, "batch");
            win.global::<BatchState>().set_after(2);
        }
        "transcode-list" => {
            tool(win, "transcode");
            win.global::<TranscodeState>().set_after(1);
        }
        "remux-delete" => {
            tool(win, "remux");
            win.global::<RemuxState>().set_after(2);
        }
        "merge-delete" => {
            tool(win, "merge");
            win.global::<MergeState>().set_after(2);
        }
        "disposal-one" | "disposal-many" | "disposal-permanent" => {
            use sharpcut_app::{DisposalRow, DisposalState};
            let d = win.global::<DisposalState>();
            let file = |name: &str, detail: &str, status| DisposalRow {
                name: name.into(),
                detail: detail.into(),
                status,
            };
            if name == "disposal-one" {
                d.set_count(1);
                d.set_size("1.4 GB".into());
                d.set_files(model(vec![file("holiday-2024.mp4", "1.4 GB", 0)]));
            } else {
                let names = [
                    "holiday-2024-01.mp4",
                    "holiday-2024-02.mp4",
                    "wedding-ceremony-camera-two-final.mkv",
                    "intro.mp4",
                    "outro.mov",
                    "beach-drone-4k-take-3.mp4",
                    "dinner.mov",
                    "sunset.mp4",
                ];
                d.set_count(42);
                d.set_size("36.8 GB".into());
                d.set_files(model(
                    (0..42)
                        .map(|i| file(names[i % names.len()], "880 MB", 0))
                        .collect::<Vec<_>>(),
                ));
                d.set_kept(model(vec![
                    file("rough-cut.mp4", "", 13),
                    file("shared-b-roll.mov", "", 10),
                ]));
                if name == "disposal-permanent" {
                    d.set_permanent(3);
                }
            }
            d.set_asking(true);
            s.set_disposal_open(true);
        }
        "disposal-report" => {
            use sharpcut_app::{DisposalRow, DisposalState};
            let d = win.global::<DisposalState>();
            let row = |name: &str, detail: &str, status| DisposalRow {
                name: name.into(),
                detail: detail.into(),
                status,
            };
            d.set_report_kind(3);
            d.set_report_count(2);
            d.set_rows(model(vec![
                row("holiday-2024-01.mp4", "", 1),
                row("holiday-2024-02.mp4", "", 1),
                row("wedding-ceremony.mkv", "Permission denied", 3),
                row("rough-cut.mp4", "", 13),
            ]));
            d.set_reporting(true);
            s.set_disposal_open(true);
        }
        "disposal-waiting" => {
            open_dialog(win, "jobs");
            win.global::<sharpcut_app::DisposalState>().set_waiting(1);
        }
        "url" => s.set_url_dialog_open(true),
        "save" => s.set_save_question(true),
        "quit" => win
            .global::<sharpcut_app::JobsState>()
            .set_quit_confirm(true),
        "chapters" => {
            let c = win.global::<ChaptersState>();
            c.set_preview("00:00 Intro\n00:25 Beach arrival\n01:51 Dinner".into());
            c.set_ready(true);
            c.set_shown(true);
            tools();
        }
        "merge" | "merge-fallback" => {
            use sharpcut_app::{MergeCell, MergeTrack};
            inputs(win);
            let m = win.global::<MergeState>();
            if name == "merge-fallback" {
                m.set_container_note("AVI cannot hold these streams, using MKV".into());
            }
            m.set_files(strs(&[
                "intro.mp4",
                "wedding-ceremony-camera-two-final.mkv",
                "outro.mov",
            ]));
            let cell = |text: &str, filled| MergeCell {
                text: text.into(),
                filled,
                ..Default::default()
            };
            let track = |title: &str, a, b, c| MergeTrack {
                title: title.into(),
                cells: model(vec![a, b, c]),
            };
            m.set_tracks(model(vec![
                track(
                    "Video",
                    cell("h264", false),
                    cell("hevc", false),
                    cell("prores", false),
                ),
                track(
                    "Audio 1",
                    cell("aac eng", false),
                    cell("opus eng", false),
                    cell("Silence", true),
                ),
            ]));
            m.set_tracks_differ(true);
            m.set_output("intro-merged.mp4".into());
            m.set_template("${FILENAME}-merged${EXT}".into());
            m.set_default_template("${FILENAME}-merged${EXT}".into());
            m.set_can_start(true);
            win.global::<MergeState>().set_shown(true);
            tools();
        }
        "remux" => {
            use sharpcut_app::RemuxRow;
            inputs(win);
            let r = win.global::<RemuxState>();
            let row = |id, stream, name: &str, kind, codec: &str| RemuxRow {
                id,
                stream,
                name: name.into(),
                kind,
                codec: codec.into(),
                on: false,
            };
            r.set_streams(model(vec![
                row(1, -1, "intro.mp4", 0, ""),
                row(1, 1, "", 1, "pcm_s16le"),
                row(2, -1, "wedding-ceremony-camera-two-final.mkv", 0, ""),
                row(2, 3, "", 2, "hdmv_pgs_subtitle"),
            ]));
            r.set_template("${FILENAME}-remuxed${EXT}".into());
            r.set_template_default("${FILENAME}-remuxed${EXT}".into());
            r.set_outputs(strs(&["intro-remuxed.mp4", "outro-remuxed.mp4"]));
            r.set_can_start(true);
            win.global::<RemuxState>().set_shown(true);
            tools();
        }
        "transcode" => {
            inputs(win);
            let o = win.global::<sharpcut_app::OptionsState>();
            o.set_codecs(strs(&["H.264", "H.265", "AV1", "VP9", "ProRes"]));
            o.set_encoders(strs(&["VideoToolbox (Hardware)", "x264 (Software)"]));
            o.set_frame_rates(strs(&["Same as source", "24", "25", "30", "60"]));
            o.set_preset_name("Holiday 1080p".into());
            o.set_quality_text("70".into());
            let t = win.global::<TranscodeState>();
            t.set_template("${FILENAME}-transcoded${EXT}".into());
            t.set_template_default("${FILENAME}-transcoded${EXT}".into());
            t.set_first_output("intro-transcoded.mp4".into());
            t.set_last_output("outro-transcoded.mp4".into());
            t.set_ready(true);
            win.global::<TranscodeState>().set_shown(true);
            tools();
        }
        "detect-tool" => {
            let d = win.global::<sharpcut_app::DetectState>();
            d.set_rules(model(
                (0..4)
                    .map(|kind| {
                        let (threshold, minimum) =
                            [("90", "0.5"), ("0.2", "2"), ("1", "3"), ("-50", "1")][kind as usize];
                        sharpcut_app::DetectRuleRow {
                            kind,
                            on: kind == 0,
                            threshold: threshold.into(),
                            minimum: minimum.into(),
                            ..Default::default()
                        }
                    })
                    .collect(),
            ));
            d.set_can_start(true);
            d.set_shown(true);
            tools();
        }
        "split" | "split-empty" => {
            use sharpcut_app::{SplitRow, SplitState};
            let split = win.global::<SplitState>();
            if name == "split" {
                let row = |name: &str, length: &str, parts: &str, status| SplitRow {
                    name: name.into(),
                    length: length.into(),
                    parts: parts.into(),
                    status,
                };
                split.set_rows(model(vec![
                    row("evening-stream.mp4", "03:12:44", "3", 0),
                    row(
                        "wedding-ceremony-and-reception-camera-two-full-length-final-version-2024.mkv",
                        "05:47:03",
                        "6",
                        0,
                    ),
                    row("broken.mp4", "", "", 1),
                    row("intro.mp4", "00:04:10", "1", 2),
                    row("monday.ts", "02:00:05", "2", 3),
                    row("sub/two-cameras.mkv", "02:58:31", "3", 4),
                ]));
                split.set_ready(2);
                split.set_can_start(true);
            }
            split.set_minutes_text("60".into());
            split.set_shown(true);
            tools();
        }
        "batch" | "batch-exact" => {
            use sharpcut_app::BatchRow;
            let b = win.global::<BatchState>();
            let row = |name: &str, output: &str, status| BatchRow {
                name: name.into(),
                output: output.into(),
                status,
                problem: "".into(),
            };
            let mut rows = vec![
                row("intro.sharpcut", "intro-cut-merged.mp4", 0),
                row("beach.sharpcut", "beach-cut-merged.mp4", 6),
                row(
                    "wedding-ceremony-camera-two-final-version.sharpcut",
                    "wedding-ceremony-camera-two-final-version-cut-merged.mkv",
                    0,
                ),
                row("broken.sharpcut", "", 1),
                row("moved.sharpcut", "moved-cut-merged.mp4", 2),
                row("edited.sharpcut", "edited-cut-merged.mp4", 3),
                row("notes.sharpcut", "", 4),
                row("sub/dinner.sharpcut", "dinner-cut-merged.mp4", 5),
                BatchRow {
                    problem: sharpcut_app::message_text::message_text(
                        &sharpcut_engine::MessageKey::ExportWorkingFolderUnset,
                    ),
                    ..row("sub/outro.sharpcut", "", 7)
                },
            ];
            for i in 1..=9 {
                let (name, out) = (
                    format!("clip{i}.sharpcut"),
                    format!("clip{i}-cut-merged.mp4"),
                );
                rows.push(row(&name, &out, 0));
            }
            b.set_ready(rows.iter().filter(|r| r.status == 0).count() as i32);
            b.set_rows(model(rows));
            b.set_template("${FILENAME}-cut-merged${EXT}".into());
            b.set_template_default("${FILENAME}-cut-merged${EXT}".into());
            b.set_cut_mode(i32::from(name == "batch-exact"));
            b.set_can_start(name == "batch");
            b.set_shown(true);
            tools();
        }
        "working-folder" | "working-folder-error" | "working-folder-default" => {
            use sharpcut_app::WorkingFolderState;
            let w = win.global::<WorkingFolderState>();
            let own = "/Users/someone/Videos/Holidays 2024/Exports";
            w.set_own(
                if name == "working-folder-default" {
                    ""
                } else {
                    own
                }
                .into(),
            );
            w.set_effective(
                if name == "working-folder-default" {
                    "/Volumes/Archive/Output"
                } else {
                    own
                }
                .into(),
            );
            w.set_source(if name == "working-folder-default" {
                1
            } else {
                0
            });
            if name == "working-folder-error" {
                w.set_error(sharpcut_app::message_text::message_text(
                    &sharpcut_engine::MessageKey::WorkingFolderReadOnly,
                ));
            }
            w.set_can_apply(name == "working-folder");
            w.set_shown(true);
            tools();
        }
        "export-working-folder" => {
            tool(win, "export");
            s.set_export_location(1);
            s.set_export_working_folder("/Users/someone/Videos/Holidays 2024/Exports".into());
        }
        "batch-empty" => {
            let b = win.global::<BatchState>();
            b.set_template("${FILENAME}-cut-merged${EXT}".into());
            b.set_template_default("${FILENAME}-cut-merged${EXT}".into());
            b.set_shown(true);
            tools();
        }
        "merge-empty" => {
            use sharpcut_app::MergeState;
            let m = win.global::<MergeState>();
            m.set_errors(strs(&["Add at least two files"]));
            m.set_template("${FILENAME}-merged${EXT}".into());
            m.set_default_template("${FILENAME}-merged${EXT}".into());
            m.set_shown(true);
            tools();
        }
        "remux-empty" => {
            let r = win.global::<RemuxState>();
            r.set_template("${FILENAME}-remuxed${EXT}".into());
            r.set_template_default("${FILENAME}-remuxed${EXT}".into());
            r.set_shown(true);
            tools();
        }
        "detect-advanced" => {
            tool(win, "detect-batch");
            win.global::<sharpcut_app::ViewsState>().set_detect(true);
        }
        "detect-batch" => {
            tool(win, "detect-tool");
            inputs(win);
            win.global::<sharpcut_app::DetectState>().set_scope(1);
        }
        "objects" => {
            vision(win, "detect");
            win.global::<sharpcut_app::ObjectsState>().set_shown(true);
        }
        _ => return false,
    }
    true
}

fn training(win: &MainWindow, name: &str, picture: slint::Image) {
    let s = win.global::<sharpcut_app::TrainingState>();
    let row = |name: &str, download: &str, disk: &str| sharpcut_app::TrainPart {
        name: name.into(),
        download: download.into(),
        disk: disk.into(),
    };
    s.set_shown(true);
    s.set_tab(match name {
        "train-setup" | "train-install" | "train-installed" | "train-confirm"
        | "train-advanced" => 1,
        "train-run" | "train-done" => 2,
        _ => 0,
    });
    s.set_dataset(
        "/Users/someone/Library/Application Support/SharpCut/training/datasets/default".into(),
    );
    s.set_video("Beach holiday 2026.mp4".into());
    s.set_video_time("00:01:12.480".into());
    s.set_video_position(0.3);
    s.set_classes(model(vec!["dog".into(), "frisbee".into()]));
    s.set_class_index(0);
    s.set_picture(picture);
    s.set_picture_width(1280);
    s.set_picture_height(720);
    s.set_frame_index(2);
    s.set_frame_count(24);
    s.set_boxes(model(vec![
        sharpcut_app::TrainBox {
            x: 0.1,
            y: 0.2,
            w: 0.3,
            h: 0.5,
            label: "dog".into(),
        },
        sharpcut_app::TrainBox {
            x: 0.55,
            y: 0.1,
            w: 0.2,
            h: 0.2,
            label: "frisbee".into(),
        },
    ]));
    s.set_parts(model(vec![
        row("uv 0.13.17", "17 MB", "30 MB"),
        row("CPython 3.12", "25 MB", "75 MB"),
        row("PyTorch 2.15, torchvision", "139 MB", "580 MB"),
        row("OpenCV, NumPy, ONNX, pycocotools…", "75 MB", "280 MB"),
        row("YOLOX 0.3.0", "3 MB", "5 MB"),
        row("YOLOX Nano, Tiny, S (COCO)", "121 MB", "128 MB"),
    ]));
    s.set_download_total("380 MB".into());
    s.set_disk_total("1.1 GB".into());
    s.set_location("/Users/someone/Library/Application Support/SharpCut/training/env".into());
    s.set_with_weights(true);
    s.set_setting_up(false);
    s.set_name("My model".into());
    s.set_version("1".into());
    s.set_epochs("100".into());
    s.set_batch("8".into());
    s.set_has_weights(true);
    s.set_pretrained(true);
    s.set_run_state(1);
    s.set_epoch(37);
    s.set_epoch_count(100);
    s.set_progress(0.37);
    s.set_loss("3.21".into());
    s.set_device("Metal".into());
    s.set_installed(matches!(
        name,
        "train-installed"
            | "train-confirm"
            | "train-advanced"
            | "train-run"
            | "train-done"
            | "train-label"
    ));
    if name == "train-install" {
        s.set_has_weights(false);
        s.set_with_weights(true);
    }
    if s.get_tab() == 1 {
        s.set_run_state(0);
    }
    if name == "train-confirm" {
        s.set_asked(2);
    }
    if name == "train-advanced" {
        win.global::<sharpcut_app::ViewsState>().set_training(true);
    }
    if name == "train-done" {
        s.set_run_state(2);
        s.set_heldout(true);
        s.set_ap50("0.82".into());
        s.set_accuracy(82);
        s.set_model_folder(
            "/Users/someone/Library/Application Support/SharpCut/training/runs/1-My-model".into(),
        );
    }
}
