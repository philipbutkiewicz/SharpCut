//! Only a Matroska file without Cues is read whole; anything else is usable at once.

#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::path::{Path, PathBuf};
use std::process::Command as Process;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::{FrameIndex, Segment};
use sharpcut_media::{Demuxer, StreamKind};
use support::{EventLog, RecordingSink, SharedNull, millis, ms};

const WAIT: Duration = Duration::from_secs(20);

fn encode(dir: &Path, name: &str, seconds: u32, extra: &[&str]) -> PathBuf {
    let path = dir.join(name);
    let status = Process::new(samples::ffmpeg())
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi"])
        .args([
            "-i",
            &format!("testsrc2=size=160x120:rate=25:duration={seconds}"),
        ])
        .args([
            "-c:v", "libx264", "-preset", "veryfast", "-g", "25", "-pix_fmt", "yuv420p",
        ])
        .args(extra)
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    path
}

fn mkv(dir: &Path, cues: bool) -> PathBuf {
    let path = encode(dir, "long.mkv", 60, &[]);
    if !cues {
        let bytes = std::fs::read(&path).unwrap();
        // The last match is the element itself; the first is the SeekHead entry.
        let at = bytes
            .windows(4)
            .rposition(|w| w == [0x1c, 0x53, 0xbb, 0x6b])
            .unwrap();
        std::fs::write(&path, &bytes[..at]).unwrap();
    }
    path
}

#[test]
fn entries_from_a_full_read_give_another_demuxer_its_seek_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = mkv(dir.path(), false);
    let mut scan = Demuxer::open(&path, None).unwrap();
    assert!(!scan.has_seek_index());
    let mut scan = Demuxer::open(&path, None).unwrap();
    while scan.read().unwrap().is_some() {}
    let mut player = Demuxer::open(&path, None).unwrap();
    player.add_seek_index(&scan.seek_index());
    assert!(player.has_seek_index());
}

#[test]
fn only_a_file_without_cues_reports_indexing_and_then_seeks_to_the_end() {
    for cues in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = mkv(dir.path(), cues);
        let sink = RecordingSink::new();
        let log = EventLog::default();
        let player = Player::new(sink.clone(), Box::new(SharedNull::new()), log.callback());
        sink.attach(player.clock());
        player.send(Command::Open {
            clips: vec![path],
            settings: PlayerSettings {
                hardware_decode: false,
                ..PlayerSettings::default()
            },
        });
        assert!(log.wait_for(1, WAIT, |e| matches!(e, Event::FrameIndexReady { .. })));
        assert!(log.wait_for(1, WAIT, |e| matches!(e, Event::Opened(_))));
        let percents: Vec<Option<u8>> = log
            .all()
            .iter()
            .filter_map(|e| match e {
                Event::Indexing { percent, .. } => Some(*percent),
                _ => None,
            })
            .collect();
        if cues {
            assert_eq!(percents, []);
            assert_eq!(player.clip_stats().scan_packets, 0);
            continue;
        }
        assert!(player.clip_stats().scan_packets >= 1500);
        assert_eq!(percents.first(), Some(&Some(0)));
        assert_eq!(percents.last(), Some(&None));
        assert!(percents[..percents.len() - 1].is_sorted(), "{percents:?}");
        player.send(Command::Seek {
            target: ms(58_000),
            scrub: false,
        });
        let deadline = std::time::Instant::now() + WAIT;
        while !sink.frames().iter().any(|f| millis(f.pts) >= 57_900.0) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn open_session(path: &Path, dir: &Path) -> (Session, Receiver<SessionEvent>) {
    let (tx, rx) = mpsc::channel();
    let session = Session::new(SessionDeps {
        sink: RecordingSink::new(),
        audio: Box::new(SharedNull::new()),
        config_dir: dir.join("cfg"),
        data_dir: dir.join("data"),
        on_event: Box::new(move |e| {
            let _ = tx.send(e);
        }),
    });
    session.send(UiCommand::OpenMedia(vec![path.to_path_buf()]));
    (session, rx)
}

fn until(rx: &Receiver<SessionEvent>, pred: impl Fn(&SessionEvent) -> bool) -> Vec<SessionEvent> {
    let mut seen = Vec::new();
    loop {
        seen.push(rx.recv_timeout(WAIT).expect("the awaited event"));
        if pred(seen.last().unwrap()) {
            return seen;
        }
    }
}

fn segments(rx: &Receiver<SessionEvent>) -> Vec<Segment> {
    match until(rx, |e| matches!(e, SessionEvent::SegmentsChanged(..))).pop() {
        Some(SessionEvent::SegmentsChanged(s, _)) => s,
        _ => unreachable!(),
    }
}

#[test]
fn indexed_files_take_edits_at_once_without_being_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let files = [
        encode(dir.path(), "a.mp4", 60, &[]),
        encode(dir.path(), "a.mkv", 60, &[]),
        encode(dir.path(), "a.ts", 60, &[]),
        encode(
            dir.path(),
            "f.mp4",
            60,
            &["-movflags", "+frag_keyframe+empty_moov"],
        ),
    ];
    for path in files {
        let (session, rx) = open_session(&path, dir.path());
        let mut seen = until(&rx, |e| matches!(e, SessionEvent::SegmentsChanged(..)));
        session.send(UiCommand::Seek {
            target: ms(30_010),
            scrub: false,
        });
        session.send(UiCommand::InsertCut);
        let cut = segments(&rx);
        // MPEG-TS starts its frames at the container start too.
        assert!(
            (millis(cut[0].start) - 30_040.0).abs() < 1.0,
            "{path:?} {cut:?}"
        );
        session.send(UiCommand::Seek {
            target: ms(45_030),
            scrub: false,
        });
        session.send(UiCommand::SetEnd);
        let cut = segments(&rx);
        assert!(
            (millis(cut[0].end.unwrap()) - 45_040.0).abs() < 1.0,
            "{path:?}"
        );
        seen.extend(rx.try_iter());
        assert!(
            !seen
                .iter()
                .any(|e| matches!(e, SessionEvent::Player(Event::Indexing { .. }))),
            "{path:?}"
        );
        session.send(UiCommand::Close);
    }
}

#[test]
fn a_file_being_indexed_says_it_is_still_opening_and_can_be_closed() {
    let dir = tempfile::tempdir().unwrap();
    let path = encode(dir.path(), "big.mkv", 900, &[]);
    let bytes = std::fs::read(&path).unwrap();
    let cues = bytes
        .windows(4)
        .rposition(|w| w == [0x1c, 0x53, 0xbb, 0x6b])
        .unwrap();
    std::fs::write(&path, &bytes[..cues]).unwrap();
    let (session, rx) = open_session(&path, dir.path());
    until(&rx, |e| {
        matches!(e, SessionEvent::Player(Event::Indexing { .. }))
    });
    session.send(UiCommand::InsertCut);
    let seen = until(&rx, |e| matches!(e, SessionEvent::Rejected(_)));
    assert!(matches!(
        seen.last(),
        Some(SessionEvent::Rejected(MessageKey::SessionBusyOpening))
    ));
    let t = std::time::Instant::now();
    session.send(UiCommand::Close);
    until(&rx, |e| {
        matches!(
            e,
            SessionEvent::Player(Event::Indexing { percent: None, .. })
        )
    });
    drop(session);
    assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
}

#[test]
fn a_frame_index_read_on_demand_agrees_with_a_full_one() {
    let dir = tempfile::tempdir().unwrap();
    let vfr = [
        "-vf",
        "setpts='PTS+if(gt(N,100),3/TB,0)'",
        "-fps_mode",
        "vfr",
    ];
    let files = [
        encode(dir.path(), "b.mp4", 12, &["-bf", "3"]),
        encode(dir.path(), "b.mkv", 12, &["-bf", "3"]),
        encode(dir.path(), "b.ts", 12, &[]),
        encode(dir.path(), "gap.mkv", 12, &vfr),
    ];
    for path in files {
        let mut demuxer = Demuxer::open(&path, None).unwrap();
        let start = demuxer.info().start;
        let tb = demuxer.info().video.as_ref().unwrap().time_base;
        let mut pts = Vec::new();
        while let Some(packet) = demuxer.read().unwrap() {
            if packet.kind == StreamKind::Video {
                pts.push(packet.pts.unwrap().pts - start.rescale(tb).pts);
            }
        }
        let full = FrameIndex::new(pts, tb);
        let lazy = FrameIndex::lazy(&path, start, tb);
        for t in (-500..16_000).step_by(137).chain([0, 5_000, 30_000]) {
            assert_eq!(lazy.snap(ms(t)), full.snap(ms(t)), "{path:?} at {t} ms");
        }
    }
}
