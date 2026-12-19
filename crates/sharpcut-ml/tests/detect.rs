use sharpcut_ml::testmodel::MANIFEST;
use sharpcut_ml::{Manifest, decode, fit, tensor};

fn manifest(layout: &str) -> Manifest {
    Manifest::parse(&MANIFEST.replace("yolox-decoded", layout)).unwrap()
}

#[test]
fn fit_keeps_the_aspect_ratio() {
    assert_eq!(fit(1920, 1080, 416, 416), (416, 234));
    assert_eq!(fit(1080, 1920, 416, 416), (234, 416));
    assert_eq!(fit(10000, 1, 32, 32), (32, 1));
}

#[test]
fn tensor_is_planar_bgr_at_the_top_left_and_padded() {
    let mut m = manifest("yolox");
    m.input.pad = 7;
    let t = tensor(&[10, 20, 30], 1, 1, &m.input);
    assert_eq!(t.len(), 3 * 32 * 32);
    assert_eq!((t[0], t[1024], t[2048]), (30.0, 20.0, 10.0));
    assert_eq!((t[1], t[32], t[1025]), (7.0, 7.0, 7.0));
}

#[test]
fn decoded_boxes_are_fractions_of_the_picture() {
    // A 64x32 picture fills the top half of the input.
    let mut out = vec![0.0f32; 4 * 7];
    out[..7].copy_from_slice(&[8.0, 8.0, 16.0, 16.0, 0.9, 1.0, 0.0]);
    let d = decode(
        &[&out],
        &manifest("yolox-decoded"),
        (32, 16),
        0.5,
        0.45,
        None,
    );
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].class, d[0].score), (0, 0.9));
    assert_eq!((d[0].x, d[0].y, d[0].w, d[0].h), (0.0, 0.0, 0.5, 1.0));
}

#[test]
fn grid_boxes_are_offset_by_their_cell() {
    let mut out = vec![0.0f32; 4 * 7];
    // Row 3 is column 1, row 1. exp(0) * 16 = 16.
    out[21..].copy_from_slice(&[0.5, 0.5, 0.0, 0.0, 1.0, 0.0, 0.8]);
    let d = decode(&[&out], &manifest("yolox"), (32, 32), 0.5, 0.45, None);
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].class, d[0].score), (1, 0.8));
    assert_eq!((d[0].x, d[0].y, d[0].w, d[0].h), (0.5, 0.5, 0.5, 0.5));
}

#[test]
fn overlapping_boxes_of_one_class_keep_the_best() {
    let mut out = Vec::new();
    for (score, class) in [(0.6, [1.0, 0.0]), (0.9, [1.0, 0.0]), (0.7, [0.0, 1.0])] {
        out.extend([16.0, 16.0, 16.0, 16.0, score, class[0], class[1]]);
    }
    out.extend([0.0; 7]);
    let d = decode(
        &[&out],
        &manifest("yolox-decoded"),
        (32, 32),
        0.5,
        0.45,
        None,
    );
    let found: Vec<_> = d.iter().map(|d| (d.class, d.score)).collect();
    assert_eq!(found, [(0, 0.9), (1, 0.7)]);
}

#[test]
fn nonsense_values_are_dropped() {
    let mut out = vec![f32::NAN; 4 * 7];
    out[..7].copy_from_slice(&[f32::INFINITY, 0.0, 1.0, 1.0, 1.0, 1.0, 0.0]);
    assert!(
        decode(
            &[&out],
            &manifest("yolox-decoded"),
            (32, 32),
            0.1,
            0.45,
            None
        )
        .is_empty()
    );
}

/// Two cells of four boxes, as YOLOv8 exports: [attributes, boxes].
#[test]
fn yolov8_columns_are_decoded_and_suppressed() {
    let boxes: [[f32; 6]; 4] = [
        [8.0, 8.0, 16.0, 16.0, 0.9, 0.1],
        [9.0, 8.0, 16.0, 16.0, 0.8, 0.0],
        [24.0, 24.0, 16.0, 16.0, 0.1, 0.7],
        [24.0, 8.0, 16.0, 16.0, 0.2, 0.2],
    ];
    let out: Vec<f32> = (0..6).flat_map(|a| boxes.map(|b| b[a])).collect();
    let d = decode(&[&out], &manifest("yolov8"), (32, 32), 0.5, 0.45, None);
    let got: Vec<_> = d.iter().map(|d| (d.class, d.score, d.x, d.y)).collect();
    assert_eq!(got, [(0, 0.9, 0.0, 0.0), (1, 0.7, 0.5, 0.5)]);
    // A looser overlap limit keeps the near twin.
    assert_eq!(
        decode(&[&out], &manifest("yolov8"), (32, 32), 0.5, 0.95, None).len(),
        3
    );
}

#[test]
fn end_to_end_rows_are_corners_score_and_class() {
    let out = [
        0.0, 0.0, 16.0, 16.0, 0.9, 1.0, //
        16.0, 16.0, 32.0, 32.0, 0.3, 0.0, //
        0.0, 0.0, 8.0, 8.0, 0.9, 7.0,
    ];
    let d = decode(
        &[&out],
        &manifest("xyxy-score-class"),
        (32, 32),
        0.5,
        0.45,
        None,
    );
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].class, d[0].w, d[0].h), (1, 0.5, 0.5));
}

/// Rows of `[cx, cy, w, h]` and of class logits with a trailing "no object".
#[test]
fn detr_takes_the_softmax_without_the_no_object_column() {
    let boxes = [0.25, 0.25, 0.5, 0.5, 0.75, 0.75, 0.5, 0.5];
    let scores = [8.0, 0.0, 0.0, 0.0, 1.0, 9.0];
    let m = manifest("detr");
    let d = decode(&[&scores, &boxes], &m, (32, 32), 0.5, 0.45, None);
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].class, d[0].x, d[0].y, d[0].w), (0, 0.0, 0.0, 0.5));
    assert!(d[0].score > 0.99);
}

#[test]
fn detr_boxes_cover_the_input_so_the_padding_is_removed() {
    // The picture fills the top half.
    let boxes = [0.5, 0.25, 0.5, 0.5];
    let m = Manifest::parse(&MANIFEST.replace(
        "layout = \"yolox-decoded\"",
        "layout = \"detr\"\nscores = \"sigmoid\"",
    ))
    .unwrap();
    let d = decode(&[&[9.0, -9.0], &boxes], &m, (32, 16), 0.5, 0.45, None);
    assert_eq!(d.len(), 1);
    assert_eq!((d[0].x, d[0].y, d[0].w, d[0].h), (0.25, 0.0, 0.5, 1.0));
}

/// Column 0 is the background, boxes are corners as fractions.
#[test]
fn ssd_rows_are_suppressed() {
    let boxes = [
        0.0, 0.0, 0.5, 0.5, //
        0.01, 0.0, 0.5, 0.5, //
        0.5, 0.5, 1.0, 1.0,
    ];
    let scores = [
        0.1, 0.9, 0.0, //
        0.2, 0.8, 0.0, //
        0.9, 0.05, 0.05,
    ];
    let d = decode(
        &[&scores, &boxes],
        &manifest("ssd"),
        (32, 32),
        0.5,
        0.45,
        None,
    );
    let got: Vec<_> = d.iter().map(|d| (d.class, d.score, d.w)).collect();
    assert_eq!(got, [(0, 0.9, 0.5)]);
}

#[test]
fn box_format_and_pixels_can_be_said() {
    let m = Manifest::parse(&MANIFEST.replace(
        "layout = \"yolox-decoded\"",
        "layout = \"ssd\"\nbackground = \"none\"\nboxes = \"cxcywh\"\nnormalized = false",
    ))
    .unwrap();
    let d = decode(
        &[&[0.0, 0.7], &[8.0, 8.0, 16.0, 16.0]],
        &m,
        (32, 32),
        0.5,
        0.45,
        None,
    );
    assert_eq!((d[0].class, d[0].x, d[0].w), (1, 0.0, 0.5));
}

#[test]
fn a_classifier_marks_the_whole_frame() {
    let m = manifest("classify");
    let d = decode(&[&[2.0, -2.0]], &m, (32, 16), 0.5, 0.45, None);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].class, 0);
    assert_eq!((d[0].x, d[0].y, d[0].w, d[0].h), (0.0, 0.0, 1.0, 1.0));
    assert!(d[0].score > 0.9 && d[0].score < 1.0);
}

#[test]
fn only_wanted_classes_are_returned() {
    let mut out = Vec::new();
    for (x, class) in [(8.0, [1.0, 0.0]), (24.0, [0.0, 1.0])] {
        out.extend([x, 8.0, 16.0, 16.0, 0.9, class[0], class[1]]);
    }
    let m = manifest("yolox-decoded");
    let run = |wanted: Option<&[usize]>| {
        decode(&[&out], &m, (32, 32), 0.5, 0.45, wanted)
            .iter()
            .map(|d| d.class)
            .collect::<Vec<_>>()
    };
    assert_eq!(run(None), [0, 1]);
    assert_eq!(run(Some(&[1])), [1]);
    assert_eq!(run(Some(&[])), Vec::<usize>::new());
}

#[test]
fn stretching_fills_the_input() {
    let m = Manifest::parse(&MANIFEST.replace("pad = 0", "resize = \"stretch\"")).unwrap();
    assert_eq!(m.input.scaled(1920, 1080), (32, 32));
    assert_eq!(manifest("yolox").input.scaled(1920, 1080), (32, 18));
}
