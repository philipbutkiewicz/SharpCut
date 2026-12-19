use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

use sharpcut_engine::export::ExportExecutor;
use sharpcut_engine::export::service::{ExportContext, ExportDeps, ExportMsg, ExportService};
use sharpcut_engine::export::types::*;
use sharpcut_engine::fs_detect::system_probe;
use sharpcut_engine::job::JobCtx;
use sharpcut_engine::jobs::{Queue, QueueMsg};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::project::MediaRef;
use sharpcut_engine::session::SessionEvent;
use sharpcut_engine::settings::Settings;
use sharpcut_engine::store::MediaIdentity;
use sharpcut_engine::{ClipId, Rgb, Segment, SegmentId};
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::{Rational, Timestamp};
use sharpcut_testmedia::{Cont, Kind, generate};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Fake {
    runs: AtomicUsize,
    hold: AtomicBool,
    panics: AtomicBool,
    encoder_fails: AtomicBool,
    encoders: Mutex<Vec<Option<String>>>,
    paths: Mutex<Vec<PathBuf>>,
}

impl ExportExecutor for Fake {
    fn run(&self, plan: &ExportPlan, ctx: &JobCtx<ExportProgress>) -> ExportReport {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let paths = plan.outputs.iter().map(|o| o.path.clone());
        self.paths.lock().unwrap().extend(paths);
        assert!(!self.panics.load(Ordering::SeqCst), "injected");
        ctx.progress_now(ExportProgress {
            output: 0,
            outputs_total: plan.outputs.len(),
            fraction: 0.5,
            phase: Phase::Copying,
        });
        while self.hold.load(Ordering::SeqCst) && !ctx.cancel_check() {
            sleep(Duration::from_millis(2));
        }
        let encoder = plan.reencode.as_ref().and_then(|o| o.encoder.clone());
        self.encoders.lock().unwrap().push(encoder.clone());
        let failed = encoder.filter(|_| self.encoder_fails.load(Ordering::SeqCst));
        ExportReport {
            outputs: failed
                .map(|encoder| OutputResult {
                    path: plan.outputs[0].path.clone(),
                    bytes: 0,
                    parts: vec![(
                        SegmentId(1),
                        PartResult::Failed(MessageKey::ToolEncoderFailed { encoder }),
                    )],
                })
                .into_iter()
                .collect(),
            cancelled: ctx.cancel_check(),
            error: None,
            warnings: Vec::new(),
        }
    }
}

enum Msg {
    Export(ExportMsg),
    Queue(QueueMsg),
}

struct Rig {
    service: ExportService,
    queue: Queue,
    rx: Receiver<Msg>,
    events: Arc<Mutex<Vec<SessionEvent>>>,
    fake: Arc<Fake>,
    context: ExportContext,
    request: ExportRequest,
    _dir: tempfile::TempDir,
}

fn secs(s: i64) -> Timestamp {
    Timestamp::new(s, Rational::new(1, 1))
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let media = dir.path().join("clip.mp4");
    fs::copy(&generate(Kind::ClosedGop, Cont::Mp4).path, &media).unwrap();
    let id = MediaIdentity::of(&media).unwrap();
    let context = ExportContext {
        media: vec![MediaRef {
            id: ClipId(0),
            path: id.path,
            size: id.size,
            mtime_unix_ms: id.mtime_unix_ms,
            duration: Some(secs(10)),
        }],
        segments: vec![Segment {
            id: SegmentId(1),
            clip: ClipId(0),
            start: secs(1),
            end: Some(secs(3)),
            name: String::new(),
            color: Rgb(0, 0, 0),
        }],
        settings: Settings::default(),
        project_file: None,
    };
    let request = ExportRequest {
        request_id: 1,
        mode: ExportMode::Separate,
        cut_mode: CutMode::Keyframe,
        snap: SnapMode::Before,
        container: Container::Mp4,
        same_as_source: false,
        chapters: false,
        template: "${FILENAME}-${SEG_NUM}${EXT}".into(),
        location: OutputLocation::NextToSource,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    };
    let (tx, rx) = channel();
    let events = Arc::new(Mutex::new(Vec::new()));
    let fake = Arc::new(Fake::default());
    let sink = events.clone();
    let tx = Arc::new(Mutex::new(tx));
    let queue_tx = tx.clone();
    let queue = Queue::new(Arc::new(move |m| {
        let _ = queue_tx.lock().unwrap().send(Msg::Queue(m));
    }));
    let mut service = ExportService::new(ExportDeps {
        emit: Arc::new(move |e| sink.lock().unwrap().push(e)),
        post: Arc::new(move |m| {
            let _ = tx.lock().unwrap().send(Msg::Export(m));
        }),
        probe: system_probe(),
        executor: fake.clone(),
    });
    service.set_busy_after(Duration::ZERO);
    Rig {
        service,
        queue,
        rx,
        events,
        fake,
        context,
        request,
        _dir: dir,
    }
}

impl Rig {
    fn prepare(&mut self, id: u64) {
        let mut req = self.request.clone();
        req.request_id = id;
        self.service
            .prepare(req, self.context.clone(), &mut self.queue);
    }

    fn start(&mut self) {
        self.service
            .start(self.request.clone(), self.context.clone(), &mut self.queue);
    }

    fn deliver(&mut self, msg: Msg) {
        match msg {
            Msg::Export(m) => self.service.on_msg(m, &mut self.queue),
            Msg::Queue(m) => {
                let Some((id, report)) = self.queue.on_msg(m) else {
                    return;
                };
                let views = self.queue.views();
                let progressed = report.is_none().then_some(id);
                self.service
                    .jobs_changed(&views, progressed, report.map(|r| (id, r)));
            }
        }
    }

    fn cancel(&mut self) {
        self.service.cancel(&mut self.queue);
    }

    fn take(&self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.events.lock().unwrap())
    }

    /// Delivers messages until an event matches.
    fn until(&mut self, pred: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
        while !self.events.lock().unwrap().iter().any(&pred) {
            let msg = self.rx.recv_timeout(WAIT).expect("no message");
            self.deliver(msg);
        }
        self.take()
    }
}

fn is_plan(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::ExportPlan(_))
}

fn is_done(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::ExportDone(..))
}

fn is_progress(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::ExportProgress(..))
}

fn plans(events: &[SessionEvent]) -> Vec<&ExportPlan> {
    events
        .iter()
        .filter_map(|e| match e {
            SessionEvent::ExportPlan(p) => Some(p.as_ref()),
            _ => None,
        })
        .collect()
}

fn report(events: &[SessionEvent]) -> &ExportReport {
    events
        .iter()
        .find_map(|e| match e {
            SessionEvent::ExportDone(_, r) => Some(r),
            _ => None,
        })
        .expect("ExportDone")
}

fn rejected(events: &[SessionEvent]) -> bool {
    events
        .iter()
        .any(|e| matches!(e, SessionEvent::Rejected(_)))
}

fn scans(events: &[SessionEvent]) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, SessionEvent::ExportScanning))
        .count()
}

#[test]
fn prepare_scans_once_then_plans_from_cache() {
    let mut r = rig();
    r.prepare(1);
    let first = r.until(is_plan);
    assert_eq!(scans(&first), 1);
    assert!(plans(&first)[0].can_start(), "{:?}", plans(&first)[0]);
    r.prepare(2);
    // Answered at once, without any message.
    let second = r.take();
    assert_eq!(scans(&second), 0);
    assert_eq!(plans(&second)[0].request_id, 2);
}

#[test]
fn scanning_event_precedes_first_plan() {
    let mut r = rig();
    r.prepare(1);
    let events = r.until(is_plan);
    assert!(matches!(events[0], SessionEvent::ExportScanning));
}

#[test]
fn only_latest_request_gets_a_plan() {
    let mut r = rig();
    r.prepare(1);
    r.prepare(2);
    let events = r.until(is_plan);
    assert_eq!(scans(&events), 1);
    let ids: Vec<u64> = plans(&events).iter().map(|p| p.request_id).collect();
    assert_eq!(ids, [2]);
}

#[test]
fn start_with_blocked_plan_is_rejected_and_no_job_starts() {
    let mut r = rig();
    r.context.segments.clear();
    r.start();
    let events = r.until(is_done);
    assert_eq!(plans(&events).len(), 1);
    assert!(rejected(&events));
    assert!(matches!(
        report(&events).error,
        Some(MessageKey::ExportNoSegments)
    ));
    assert_eq!(r.fake.runs.load(Ordering::SeqCst), 0);
}

#[test]
fn start_runs_job_and_emits_progress_then_done() {
    let mut r = rig();
    // Not prepared: start scans first.
    r.start();
    let events = r.until(is_done);
    let progress = events.iter().position(is_progress).unwrap();
    assert!(progress < events.iter().position(is_done).unwrap());
    assert!(!report(&events).cancelled && report(&events).error.is_none());
    assert_eq!(r.fake.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn cancel_emits_done_with_cancelled_true() {
    let mut r = rig();
    r.fake.hold.store(true, Ordering::SeqCst);
    r.start();
    r.until(is_progress);
    r.cancel();
    assert!(report(&r.until(is_done)).cancelled);
}

#[test]
fn cancel_before_the_job_starts_still_emits_done() {
    let mut r = rig();
    r.start();
    r.cancel();
    let events = r.take();
    assert!(report(&events).cancelled);
    assert_eq!(r.fake.runs.load(Ordering::SeqCst), 0);
}

#[test]
fn a_prepare_does_not_drop_a_waiting_start() {
    let mut r = rig();
    r.start();
    r.prepare(5);
    r.until(is_done);
    assert_eq!(r.fake.runs.load(Ordering::SeqCst), 1);
}

#[test]
fn second_start_while_running_is_queued() {
    let mut r = rig();
    r.fake.hold.store(true, Ordering::SeqCst);
    r.start();
    r.until(is_progress);
    r.start();
    let events = r.take();
    assert!(!rejected(&events) && !events.iter().any(is_done));
    r.fake.hold.store(false, Ordering::SeqCst);
    r.until(is_done);
    r.until(is_done);
    assert_eq!(r.fake.runs.load(Ordering::SeqCst), 2);
}

#[test]
fn close_keeps_the_running_export() {
    let mut r = rig();
    r.fake.hold.store(true, Ordering::SeqCst);
    r.start();
    r.until(is_progress);
    r.service.close();
    r.fake.hold.store(false, Ordering::SeqCst);
    assert!(!report(&r.until(is_done)).cancelled);
}

#[test]
fn changed_source_invalidates_cache() {
    let mut r = rig();
    r.prepare(1);
    r.until(is_plan);
    let path = r.context.media[0].path.clone();
    let mut data = fs::read(&path).unwrap();
    data.extend([0; 16]);
    fs::write(&path, data).unwrap();
    r.prepare(2);
    let events = r.until(is_plan);
    assert_eq!(scans(&events), 1);
    assert!(
        plans(&events)[0]
            .blockers
            .iter()
            .any(|b| b.kind == BlockerKind::SourceChanged)
    );
}

#[test]
fn an_unreadable_source_is_reported_and_scanned_again_next_time() {
    let mut r = rig();
    let path = r.context.media[0].path.clone();
    fs::write(&path, b"junk").unwrap();
    r.prepare(1);
    let events = r.until(is_plan);
    assert!(rejected(&events));
    assert!(!plans(&events)[0].can_start());
    r.prepare(2);
    assert_eq!(scans(&r.until(is_plan)), 1);
}

#[test]
fn a_panicking_executor_still_ends_with_done() {
    let mut r = rig();
    r.fake.panics.store(true, Ordering::SeqCst);
    r.start();
    assert!(report(&r.until(is_done)).error.is_some());
}

#[test]
fn start_writes_the_names_the_preview_showed() {
    let mut r = rig();
    r.request.template = "${EPOCH_MS}${EXT}".into();
    r.prepare(1);
    let events = r.until(is_plan);
    let previewed = plans(&events)[0].outputs[0].path.clone();
    std::thread::sleep(Duration::from_millis(20));
    r.request.request_id = 1;
    r.start();
    r.until(is_done);
    assert_eq!(*r.fake.paths.lock().unwrap(), [previewed]);
}

#[test]
fn a_quick_plan_is_not_announced() {
    let mut r = rig();
    r.service.set_busy_after(Duration::from_secs(10));
    r.prepare(1);
    assert_eq!(scans(&r.until(is_plan)), 0);
}

#[test]
fn a_slow_plan_is_announced_once() {
    let mut r = rig();
    r.service.set_busy_after(Duration::from_millis(1));
    r.prepare(1);
    // The window is delivered only after the timer has fired.
    sleep(Duration::from_millis(500));
    let mut held: Vec<Msg> = r.rx.try_iter().collect();
    held.sort_by_key(|m| !matches!(m, Msg::Export(ExportMsg::Slow(_))));
    for msg in held {
        r.deliver(msg);
    }
    let events = r.until(is_plan);
    assert_eq!(scans(&events), 1);
}

#[test]
fn a_changed_segment_is_read_and_an_option_change_is_not() {
    let mut r = rig();
    r.prepare(1);
    r.until(is_plan);
    r.request.cut_mode = CutMode::Exact;
    r.request.snap = SnapMode::After;
    r.prepare(2);
    // Answered from the cache, without any message.
    assert_eq!(plans(&r.take()).len(), 1);
    r.context.segments[0].end = Some(secs(8));
    r.prepare(3);
    assert_eq!(scans(&r.until(is_plan)), 1);
}

/// The planner must not read a long file through.
#[test]
fn a_thirty_minute_file_is_planned_within_a_second() {
    let fx = generate(Kind::LongSparse, Cont::Mp4);
    let mut r = rig();
    let id = MediaIdentity::of(&fx.path).unwrap();
    let media = &mut r.context.media[0];
    (media.path, media.size, media.mtime_unix_ms) = (id.path, id.size, id.mtime_unix_ms);
    r.context.segments[0].start = secs(600);
    r.context.segments[0].end = Some(secs(1500));
    let started = Instant::now();
    r.prepare(1);
    let events = r.until(is_plan);
    let took = started.elapsed();
    println!("planned in {took:?}");
    assert!(plans(&events)[0].can_start(), "{:?}", plans(&events)[0]);
    assert!(took < Duration::from_secs(1), "{took:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn failed_hardware_encoder_offers_retry_with_software() {
    let mut r = rig();
    r.request.reencode = Some(sharpcut_engine::tools::TranscodeOptions {
        encoder: Some("h264_videotoolbox".into()),
        ..Default::default()
    });
    r.fake.encoder_fails.store(true, Ordering::SeqCst);
    r.start();
    r.until(is_done);
    let view = r.queue.views().pop().unwrap();
    assert!(view.can_retry_software, "{view:?}");

    r.fake.encoder_fails.store(false, Ordering::SeqCst);
    r.queue.retry_software(view.id).unwrap();
    while r.queue.busy() {
        let msg = r.rx.recv_timeout(WAIT).expect("no message");
        r.deliver(msg);
    }
    let ran = r.fake.encoders.lock().unwrap().clone();
    assert_eq!(
        ran,
        [Some("h264_videotoolbox".into()), Some("libx264".into())]
    );
}
