//! A real Session driven to export, shared by the export matrix and failure tests.
#![allow(dead_code)]

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use sharpcut_engine::audio::NullBackend;
use sharpcut_engine::export::types::*;
use sharpcut_engine::session::{Session, SessionDeps, SessionEvent, UiCommand};
use sharpcut_engine::{Segment, SegmentId};
use sharpcut_media::export::index::scan_packets;
use sharpcut_media::export::{Container, CutMode, SnapMode};
use sharpcut_media::{Rational, Timestamp, probe};
use sharpcut_testmedia::{Cont, Facts, Kind, assert_clean, generate, inspect};

use crate::support::RecordingSink;

const WAIT: Duration = Duration::from_secs(120);
const US: Rational = Rational::new(1, 1_000_000);

pub struct Source {
    pub path: PathBuf,
    /// Segment time of source frame n.
    pub times: Vec<Timestamp>,
    pub duration: Timestamp,
    offset: i64,
}

impl Source {
    pub fn frame_at(&self, t: Timestamp) -> u32 {
        self.times.partition_point(|x| *x < t) as u32
    }

    pub fn len(&self) -> u32 {
        self.times.len() as u32
    }
}

pub struct Rig {
    pub session: Session,
    events: Receiver<SessionEvent>,
    pub sources: Vec<Source>,
    pub segments: Vec<Segment>,
    pub dir: tempfile::TempDir,
}

pub fn container_of(cont: Cont) -> Container {
    match cont {
        Cont::Mp4 => Container::Mp4,
        Cont::Mov => Container::Mov,
        Cont::Mkv => Container::Mkv,
        Cont::Ts => Container::MpegTs,
    }
}

pub fn source_of(path: &Path, offset: i64) -> Source {
    let info = probe(path).unwrap();
    let index = scan_packets(path, &|| false).unwrap();
    let vi = info.video.as_ref().unwrap().index;
    let v = index.streams.iter().find(|s| s.stream == vi).unwrap();
    let origin = info.start.rescale(v.time_base).pts;
    let mut pts: Vec<i64> = v.packets.iter().filter_map(|p| p.time()).collect();
    pts.sort_unstable();
    Source {
        path: path.to_path_buf(),
        times: pts
            .into_iter()
            .map(|p| Timestamp::new(p - origin, v.time_base))
            .collect(),
        duration: info.duration.unwrap(),
        offset,
    }
}

impl Rig {
    pub fn new(kind: Kind, cont: Cont) -> Rig {
        Rig::of(&[(kind, cont)])
    }

    pub fn of(fixtures: &[(Kind, Cont)]) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let paths = fixtures
            .iter()
            .enumerate()
            .map(|(i, &(kind, cont))| {
                let fx = generate(kind, cont);
                let name = fx.path.file_name().unwrap().to_string_lossy().into_owned();
                let to = dir
                    .path()
                    .join(if i == 0 { name } else { format!("{i}-{name}") });
                fs::copy(&fx.path, &to).unwrap();
                to
            })
            .collect();
        Rig::open(dir, paths)
    }

    pub fn open(dir: tempfile::TempDir, paths: Vec<PathBuf>) -> Rig {
        let mut offset = 0;
        let sources = paths
            .iter()
            .map(|p| {
                let s = source_of(p, offset);
                offset += s.duration.rescale(US).pts;
                s
            })
            .collect();
        let sink = RecordingSink::new();
        let (tx, events) = channel();
        let tx = Mutex::new(tx);
        let session = Session::new(SessionDeps {
            sink: sink.clone(),
            audio: Box::new(NullBackend::new()),
            config_dir: dir.path().join("cfg"),
            data_dir: dir.path().join("data"),
            on_event: Box::new(move |e| {
                let _ = tx.lock().unwrap().send(e);
            }),
        });
        sink.attach(session.clock());
        let mut rig = Rig {
            session,
            events,
            sources,
            segments: Vec::new(),
            dir,
        };
        rig.session.send(UiCommand::OpenMedia(paths));
        rig.changed();
        // Opening several files marks each of them whole.
        while let Some(id) = rig.segments.first().map(|s| s.id) {
            rig.session.send(UiCommand::RemoveSegment(id));
            rig.changed();
        }
        rig
    }

    pub fn until<T>(&self, mut pick: impl FnMut(&SessionEvent) -> Option<T>) -> T {
        loop {
            let e = self.events.recv_timeout(WAIT).expect("event");
            if let Some(found) = pick(&e) {
                return found;
            }
        }
    }

    /// Seeks report the selection alone; an edit ends with `UndoState`.
    fn changed(&mut self) {
        let mut segments = None;
        self.segments = self.until(|e| match e {
            SessionEvent::SegmentsChanged(s, _) => {
                segments = Some(s.clone());
                None
            }
            SessionEvent::UndoState { .. } => segments.take(),
            SessionEvent::Rejected(k) => panic!("rejected: {k:?}"),
            _ => None,
        });
    }

    fn edit(&mut self, at: Timestamp, command: UiCommand) {
        self.session.send(UiCommand::Seek {
            target: at,
            scrub: false,
        });
        self.session.send(command);
        self.changed();
    }

    fn timeline(&self, clip: usize, t: Timestamp) -> Timestamp {
        let offset = self.sources[clip].offset;
        if offset == 0 {
            t
        } else {
            Timestamp::new(offset + t.rescale(US).pts + 1, US)
        }
    }

    /// Frames `from..to` of source `clip`.
    pub fn mark(&mut self, clip: usize, from: u32, to: u32) -> SegmentId {
        let at = self.timeline(clip, self.sources[clip].times[from as usize]);
        self.edit(at, UiCommand::InsertCut);
        let id = self.segments.last().unwrap().id;
        if to < self.sources[clip].len() {
            let at = self.timeline(clip, self.sources[clip].times[to as usize]);
            self.edit(at, UiCommand::SetEnd);
        }
        id
    }

    pub fn rename(&mut self, id: SegmentId, name: &str) {
        self.session.send(UiCommand::Rename {
            id,
            name: name.into(),
        });
        self.changed();
    }

    pub fn move_to(&mut self, id: SegmentId, index: usize) {
        self.session.send(UiCommand::Reorder { id, index });
        self.changed();
    }

    pub fn plan(&self, req: &ExportRequest) -> ExportPlan {
        self.session.send(UiCommand::ExportPrepare(req.clone()));
        self.until(|e| match e {
            SessionEvent::ExportPlan(p) if p.request_id == req.request_id => {
                Some(p.as_ref().clone())
            }
            _ => None,
        })
    }

    pub fn start(&self, req: &ExportRequest) {
        self.session.send(UiCommand::ExportStart(req.clone()));
    }

    pub fn done(&self) -> ExportReport {
        self.until(|e| match e {
            SessionEvent::ExportDone(_, r) => Some(r.clone()),
            _ => None,
        })
    }

    pub fn export(&self, req: &ExportRequest) -> ExportReport {
        self.start(req);
        self.done()
    }

    /// Plans, expects no blocker, exports, expects every part done.
    pub fn run(&self, req: &ExportRequest) -> (ExportPlan, ExportReport) {
        let plan = self.plan(req);
        assert!(plan.can_start(), "{:?}", plan.blockers);
        let report = self.export(req);
        assert!(report.error.is_none() && !report.cancelled, "{report:?}");
        assert!(
            report
                .outputs
                .iter()
                .flat_map(|o| &o.parts)
                .all(|p| matches!(p.1, PartResult::Done { .. })),
            "{report:?}"
        );
        assert_eq!(report.outputs.len(), plan.outputs.len());
        (plan, report)
    }

    /// The source frames a planned part holds.
    pub fn frames(&self, part: &PartPlan) -> Range<u32> {
        let clip = self
            .segments
            .iter()
            .find(|s| s.id == part.segment)
            .unwrap()
            .clip;
        let mut clips: Vec<_> = self.segments.iter().map(|s| s.clip).collect();
        clips.sort();
        clips.dedup();
        // Clip ids follow the order of the files.
        let i = if self.sources.len() == 1 {
            0
        } else {
            clips.iter().position(|c| *c == clip).unwrap()
        };
        let s = &self.sources[i];
        s.frame_at(part.actual_start)..s.frame_at(part.end)
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        self.session.send(UiCommand::Close);
        let left = part_files(self.dir.path());
        assert!(left.is_empty(), "part files left: {left:?}");
    }
}

pub fn part_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.path().is_dir() {
            out.extend(part_files(&e.path()));
        } else if name.ends_with(".part") && !name.starts_with("._") {
            out.push(e.path());
        }
    }
    out
}

pub fn request(mode: ExportMode, cut_mode: CutMode, container: Container) -> ExportRequest {
    ExportRequest {
        request_id: 1,
        mode,
        cut_mode,
        snap: SnapMode::Before,
        container,
        same_as_source: false,
        chapters: mode == ExportMode::Merge,
        template: match mode {
            ExportMode::Separate => "${FILENAME}-${SEG_NUM}${EXT}".into(),
            ExportMode::Merge => "${FILENAME}-merged${EXT}".into(),
        },
        location: OutputLocation::NextToSource,
        working_folder: None,
        on_exists: OnExists::AutoNumber,
        consent: Default::default(),
        streams: Default::default(),
        segments: None,
        write_log: false,
        after: sharpcut_engine::settings::AfterMode::Keep,
        reencode: None,
    }
}

pub fn consent_all(req: &mut ExportRequest, plan: &ExportPlan, consent: Consent) {
    for c in &plan.consent_needed {
        req.consent.insert(c.segment, consent);
    }
}

pub fn clean(path: &Path) -> Facts {
    let f = inspect(path);
    assert_clean(&f);
    f
}

pub fn counters(f: &Facts) -> Vec<u32> {
    f.frame_counters.iter().map(|c| c.unwrap()).collect()
}

/// `got` is the parts in order. Unless `exact`, a part may be followed by up to
/// two reference frames from past its end.
pub fn assert_parts(got: &[u32], parts: &[Range<u32>], exact: bool) {
    let mut at = 0;
    for (n, part) in parts.iter().enumerate() {
        for want in part.clone() {
            assert_eq!(
                got.get(at),
                Some(&want),
                "part {n} {part:?}, frame {at} of {got:?}"
            );
            at += 1;
        }
        let mut extra = 0;
        while !exact
            && extra < 2
            && got.get(at).is_some_and(|&g| {
                g >= part.end
                    && g < part.end + 8
                    && parts.get(n + 1).is_none_or(|next| next.start != g)
            })
        {
            at += 1;
            extra += 1;
        }
    }
    assert_eq!(at, got.len(), "extra frames {:?} in {got:?}", &got[at..]);
}

/// MP4 and MOV trim the tail with their edit list.
pub fn trims(c: Container) -> bool {
    matches!(c, Container::Mp4 | Container::Mov)
}
