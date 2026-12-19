use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc;

use sharpcut_engine::detect::{
    DetectError, DetectJob, DetectRequest, DetectResult, FrameBoxes, job, markers,
};
use sharpcut_engine::job::{JobEvent, JobRunner};
use sharpcut_engine::jobs::Queue;
use sharpcut_engine::markers::{Marker, MarkerKind};
use sharpcut_engine::ml::{Detection, ModelStore, testmodel};
use sharpcut_media::Rational;
use sharpcut_testmedia::ffmpeg_bin;

struct Fixture {
    _dir: tempfile::TempDir,
    request: DetectRequest,
}

/// Black, white from 2 s to 5 s, black until 7 s.
fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let video: PathBuf = dir.path().join("v.mkv");
    let source = "color=black:s=64x64:r=10:d=2[a];color=white:s=64x64:r=10:d=3[b];\
                  color=black:s=64x64:r=10:d=2[c];[a][b][c]concat=n=3";
    let status = Command::new(ffmpeg_bin())
        .args([
            "-v", "error", "-y", "-f", "lavfi", "-i", source, "-c:v", "mpeg4",
        ])
        .arg(&video)
        .status()
        .unwrap();
    assert!(status.success());
    testmodel::write(&dir.path().join("src")).unwrap();
    let models = dir.path().join("models");
    let model = ModelStore::new(models.clone())
        .import(&dir.path().join("src"))
        .unwrap();
    let request = DetectRequest {
        source: video,
        models_dir: models,
        model,
        every_ms: 500,
        confidence: 0.5,
        iou: None,
        classes: None,
        accel: sharpcut_engine::ml::Accel::Auto,
    };
    Fixture { _dir: dir, request }
}

fn run(request: DetectRequest, cancel: bool) -> (DetectResult, Vec<f32>) {
    let (tx, rx) = mpsc::channel();
    let runner = JobRunner::new();
    let handle = runner
        .spawn(
            DetectJob(request),
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
        )
        .unwrap();
    if cancel {
        handle.cancel();
    }
    let mut progress = Vec::new();
    loop {
        match rx.recv().unwrap() {
            JobEvent::Progress(_, p) => progress.push(p),
            JobEvent::Finished(_, result) => return (result, progress),
        }
    }
}

fn seconds(r: Rational) -> f64 {
    f64::from(r.num) / f64::from(r.den)
}

fn span(m: &Marker) -> (f64, f64, &str) {
    (seconds(m.start), seconds(m.end), &m.label)
}

#[test]
fn the_white_part_becomes_one_marker() {
    let f = fixture();
    let (result, progress) = run(f.request.clone(), false);
    assert_eq!(result.error, None);
    assert!(!result.cancelled);
    assert!(result.provider.is_some());
    assert_eq!(result.markers.len(), 1, "{:?}", result.markers);
    let m = &result.markers[0];
    assert_eq!(m.kind, MarkerKind::Object);
    assert_eq!(span(m), (2.0, 5.0, "bright"));
    assert!(m.confidence > 0.9);
    assert_eq!(result.frames.len(), 14);
    let hit = result.frames.iter().find(|f| f.time_ms == 2000).unwrap();
    assert_eq!(hit.boxes.len(), 1);
    assert!(progress.iter().all(|p| (0.0..=1.0).contains(p)));
}

#[test]
fn cancel_and_errors_are_reported() {
    let f = fixture();
    let (result, _) = run(f.request.clone(), true);
    assert!(result.cancelled);
    assert_eq!(result.error, None);

    let mut request = f.request.clone();
    request.model = "missing".into();
    assert_eq!(run(request, false).0.error, Some(DetectError::Model));

    let mut request = f.request.clone();
    request.source = "/nonexistent.mkv".into();
    assert_eq!(run(request, false).0.error, Some(DetectError::Media));
}

#[test]
fn only_the_chosen_classes_are_marked() {
    let f = fixture();
    // The white part is all "bright", class 0.
    let mut request = f.request.clone();
    request.classes = Some(vec![1]);
    let (result, _) = run(request, false);
    assert!(result.markers.is_empty());
    assert!(result.frames.iter().all(|f| f.boxes.is_empty()));

    let mut request = f.request.clone();
    request.classes = Some(vec![0]);
    assert_eq!(run(request, false).0.markers.len(), 1);
}

#[test]
fn a_single_missed_sample_is_bridged_and_classes_stay_apart() {
    let hit = |class, score| Detection {
        class,
        score,
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    };
    let at = |time_ms, boxes| FrameBoxes { time_ms, boxes };
    let frames = [
        at(0, vec![hit(0, 0.5)]),
        at(1000, vec![]),
        at(2000, vec![hit(0, 0.9), hit(1, 0.4), hit(1, 0.6)]),
        at(3000, vec![]),
        at(4000, vec![]),
        at(5000, vec![hit(0, 0.7)]),
    ];
    let classes = ["cat".to_string(), "dog".to_string()];
    let found = markers(&frames, &classes, 1000, 5500);
    let spans: Vec<_> = found.iter().map(span).collect();
    assert_eq!(
        spans,
        [(0.0, 3.0, "cat"), (2.0, 3.0, "dog"), (5.0, 5.5, "cat")]
    );
    assert_eq!(found[0].confidence, 0.9);
    assert_eq!(found[1].confidence, 0.6);
}

#[test]
fn a_queued_detection_reports_markers_and_boxes() {
    let f = fixture();
    let (tx, msgs) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let mut queue = Queue::new(Arc::new(move |m| {
        let _ = tx.lock().unwrap().send(m);
    }));
    queue.push(job(f.request.clone()));
    let report = loop {
        let m = msgs
            .recv_timeout(std::time::Duration::from_secs(60))
            .unwrap();
        if let Some((_, Some(report))) = queue.on_msg(m) {
            break report;
        }
    };
    assert_eq!(report.error, None);
    let found = report.objects.expect("what was found");
    assert_eq!(found.source, f.request.source);
    assert_eq!(found.result.markers.len(), 1);
    assert!(!found.result.frames.is_empty());
}
