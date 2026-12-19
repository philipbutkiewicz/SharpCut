use sharpcut_train::dataset::{BBox, Dataset, DatasetError, NotReady};

fn pixels(w: u32, h: u32) -> Vec<u8> {
    vec![128; (w * h * 4) as usize]
}

fn bbox(class: usize, x: f32, y: f32, w: f32, h: f32) -> BBox {
    BBox { class, x, y, w, h }
}

#[test]
fn saves_and_reloads_classes_frames_and_boxes() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    assert_eq!(d.add_class(" cat ").unwrap(), 0);
    assert_eq!(d.add_class("dog").unwrap(), 1);
    let i = d.add_frame(&pixels(64, 48), 64, 48).unwrap();
    d.add_box(i, bbox(1, 4.0, 5.0, 10.0, 12.0)).unwrap();

    let d = Dataset::open(dir.path()).unwrap();
    assert_eq!(d.classes(), ["cat", "dog"]);
    assert_eq!(d.frames().len(), 1);
    let f = &d.frames()[0];
    assert_eq!((f.width, f.height), (64, 48));
    assert_eq!(f.boxes, [bbox(1, 4.0, 5.0, 10.0, 12.0)]);
    assert!(d.frame_path(0).unwrap().is_file());
}

#[test]
fn writes_coco() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_class("cat").unwrap();
    let i = d.add_frame(&pixels(32, 32), 32, 32).unwrap();
    d.add_box(i, bbox(0, 1.0, 2.0, 8.0, 4.0)).unwrap();
    let text = std::fs::read_to_string(dir.path().join("annotations.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["categories"][0]["id"], 1);
    assert_eq!(v["categories"][0]["name"], "cat");
    assert_eq!(v["annotations"][0]["category_id"], 1);
    assert_eq!(
        v["annotations"][0]["bbox"],
        serde_json::json!([1.0, 2.0, 8.0, 4.0])
    );
    assert_eq!(v["annotations"][0]["area"], 32.0);
    assert_eq!(v["images"][0]["file_name"], "frame-0001.png");
}

#[test]
fn boxes_are_clamped_and_tiny_ones_refused() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_class("cat").unwrap();
    let i = d.add_frame(&pixels(40, 30), 40, 30).unwrap();
    d.add_box(i, bbox(0, -5.0, 20.0, 100.0, 100.0)).unwrap();
    assert_eq!(d.frames()[0].boxes, [bbox(0, 0.0, 20.0, 40.0, 10.0)]);
    assert!(matches!(
        d.add_box(i, bbox(0, 3.0, 3.0, 1.0, 9.0)),
        Err(DatasetError::BadBox)
    ));
    assert!(matches!(
        d.add_box(i, bbox(7, 3.0, 3.0, 9.0, 9.0)),
        Err(DatasetError::BadBox)
    ));
    d.remove_box(i, 0).unwrap();
    assert!(d.frames()[0].boxes.is_empty());
}

#[test]
fn class_names_are_unique_and_removal_reindexes() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_class("a").unwrap();
    d.add_class("b").unwrap();
    assert!(matches!(d.add_class("a"), Err(DatasetError::BadName)));
    assert!(matches!(d.add_class("  "), Err(DatasetError::BadName)));
    assert!(matches!(d.rename_class(1, "a"), Err(DatasetError::BadName)));
    d.rename_class(1, "bee").unwrap();
    let i = d.add_frame(&pixels(40, 30), 40, 30).unwrap();
    d.add_box(i, bbox(0, 0.0, 0.0, 5.0, 5.0)).unwrap();
    d.add_box(i, bbox(1, 9.0, 9.0, 5.0, 5.0)).unwrap();
    d.remove_class(0).unwrap();
    assert_eq!(d.classes(), ["bee"]);
    assert_eq!(d.frames()[0].boxes, [bbox(0, 9.0, 9.0, 5.0, 5.0)]);
}

#[test]
fn removing_a_frame_deletes_its_picture_and_names_are_not_reused_below_the_highest() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_frame(&pixels(8, 8), 8, 8).unwrap();
    d.add_frame(&pixels(8, 8), 8, 8).unwrap();
    let first = d.frame_path(0).unwrap();
    d.remove_frame(0).unwrap();
    assert!(!first.exists());
    d.add_frame(&pixels(8, 8), 8, 8).unwrap();
    assert!(d.frame_path(1).unwrap().ends_with("frame-0003.png"));
}

#[test]
fn readiness() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    assert_eq!(d.ready(), Err(NotReady::NoClasses));
    d.add_class("cat").unwrap();
    assert_eq!(d.ready(), Err(NotReady::NoBoxes));
    let i = d.add_frame(&pixels(40, 30), 40, 30).unwrap();
    d.add_box(i, bbox(0, 0.0, 0.0, 5.0, 5.0)).unwrap();
    assert_eq!(d.ready(), Ok(()));
}

#[test]
fn an_unreadable_file_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("annotations.json"), "{broken").unwrap();
    assert!(matches!(
        Dataset::open(dir.path()),
        Err(DatasetError::Unreadable)
    ));
}

#[test]
fn file_names_cannot_leave_the_images_folder() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("annotations.json"),
        r#"{"images":[{"id":9,"file_name":"../../secret.png","width":4,"height":4}],
            "annotations":[],"categories":[{"id":5,"name":"x"}]}"#,
    )
    .unwrap();
    assert!(matches!(
        Dataset::open(dir.path()),
        Err(DatasetError::Unreadable)
    ));
}

#[test]
fn foreign_ids_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("annotations.json"),
        r#"{"images":[{"id":9,"file_name":"a.png","width":100,"height":100}],
            "annotations":[{"id":3,"image_id":9,"category_id":7,"bbox":[1,1,10,10]}],
            "categories":[{"id":7,"name":"y"},{"id":5,"name":"x"}]}"#,
    )
    .unwrap();
    let d = Dataset::open(dir.path()).unwrap();
    assert_eq!(d.classes(), ["x", "y"]);
    assert_eq!(d.frames()[0].boxes[0].class, 1);
}

#[test]
fn a_saved_frame_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    let mut data = pixels(6, 4);
    data[0] = 9;
    d.add_frame(&data, 6, 4).unwrap();
    assert_eq!(d.read_frame(0).unwrap(), (data, 6, 4));
}

#[test]
fn annotations_with_fields_we_do_not_keep_are_copied_before_the_first_write() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("annotations.json");
    let copy = dir.path().join("annotations.json.orig");
    let foreign = r#"{"licenses":[{"id":1}],"images":[],"annotations":[],"categories":[]}"#;
    std::fs::write(&file, foreign).unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_class("cat").unwrap();
    d.add_class("dog").unwrap();
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), foreign);

    // Our own file needs no copy.
    std::fs::remove_file(&copy).unwrap();
    let mut d = Dataset::open(dir.path()).unwrap();
    d.add_class("fox").unwrap();
    assert!(!copy.exists());
}
