use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use sharpcut_engine::session::UiCommand;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceKind {
    OpenInstead,
    AddAsSegment,
    OpenAllAsSubsequent,
    AddAllAsSubsequent,
    MergeFiles,
}

impl ChoiceKind {
    /// The numbering the Slint dialog uses to pick a label.
    pub fn code(self) -> i32 {
        match self {
            ChoiceKind::OpenInstead => 0,
            ChoiceKind::AddAsSegment => 1,
            ChoiceKind::OpenAllAsSubsequent => 2,
            ChoiceKind::AddAllAsSubsequent => 3,
            ChoiceKind::MergeFiles => 4,
        }
    }

    pub fn command(self, files: Vec<PathBuf>) -> Option<UiCommand> {
        match self {
            ChoiceKind::OpenInstead | ChoiceKind::OpenAllAsSubsequent => {
                Some(UiCommand::OpenMedia(files))
            }
            ChoiceKind::AddAsSegment | ChoiceKind::AddAllAsSubsequent => {
                Some(UiCommand::AddMedia(files))
            }
            ChoiceKind::MergeFiles => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromptChoice {
    pub kind: ChoiceKind,
    pub enabled: bool,
}

/// Cancel is always offered by the dialog and is not listed. `direct` means open without asking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptSpec {
    pub direct: bool,
    pub choices: Vec<PromptChoice>,
}

impl PromptSpec {
    /// Merge opens a dialog instead of sending a command.
    pub fn with_merge_available(mut self, available: bool) -> PromptSpec {
        for c in &mut self.choices {
            if c.kind == ChoiceKind::MergeFiles {
                c.enabled = available;
            }
        }
        self
    }
}

pub fn open_prompt(open_project: bool, file_count: usize) -> PromptSpec {
    let on = |kind| PromptChoice {
        kind,
        enabled: true,
    };
    let merge = PromptChoice {
        kind: ChoiceKind::MergeFiles,
        enabled: false,
    };
    let (direct, choices) = match (open_project, file_count) {
        (_, 0) => (false, vec![]),
        (false, 1) => (true, vec![]),
        (true, 1) => (
            false,
            vec![on(ChoiceKind::OpenInstead), on(ChoiceKind::AddAsSegment)],
        ),
        (true, _) => (
            false,
            vec![
                on(ChoiceKind::OpenAllAsSubsequent),
                on(ChoiceKind::AddAllAsSubsequent),
                merge,
            ],
        ),
        (false, _) => (false, vec![on(ChoiceKind::OpenAllAsSubsequent), merge]),
    };
    PromptSpec { direct, choices }
}

/// Collects files that arrive one at a time (a multi-file drop) into one list. The clock is passed in so tests need no sleeping.
pub struct DropBurst {
    quiet: Duration,
    files: Vec<PathBuf>,
    last: Duration,
}

impl DropBurst {
    pub const QUIET: Duration = Duration::from_millis(150);

    pub fn new(quiet: Duration) -> DropBurst {
        DropBurst {
            quiet,
            files: Vec::new(),
            last: Duration::ZERO,
        }
    }

    pub fn push(&mut self, file: PathBuf, now: Duration) {
        self.files.push(file);
        self.last = now;
    }

    pub fn is_pending(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn take_ready(&mut self, now: Duration) -> Option<Vec<PathBuf>> {
        if self.files.is_empty() || now.saturating_sub(self.last) < self.quiet {
            return None;
        }
        Some(std::mem::take(&mut self.files))
    }
}

/// The next enabled choice in the direction of `delta` (wrapping), or `current` when none is enabled.
pub fn next_enabled(choices: &[PromptChoice], current: usize, delta: i32) -> usize {
    let n = choices.len();
    if n == 0 {
        return 0;
    }
    let step = if delta < 0 { n - 1 } else { 1 };
    let mut i = current;
    for _ in 0..n {
        i = (i + step) % n;
        if choices[i].enabled {
            return i;
        }
    }
    current
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    Shown,
    Queued,
    Dropped,
}

/// At most one modal is active; later requests wait in order. The queue is capped so a runaway drop source cannot grow it.
pub struct ModalQueue<T> {
    active: Option<T>,
    waiting: VecDeque<T>,
}

impl<T> Default for ModalQueue<T> {
    fn default() -> Self {
        ModalQueue {
            active: None,
            waiting: VecDeque::new(),
        }
    }
}

impl<T> ModalQueue<T> {
    pub const CAP: usize = 8;

    pub fn push(&mut self, item: T) -> Pushed {
        if self.active.is_none() {
            self.active = Some(item);
            Pushed::Shown
        } else if self.waiting.len() < Self::CAP {
            self.waiting.push_back(item);
            Pushed::Queued
        } else {
            Pushed::Dropped
        }
    }

    pub fn active(&self) -> Option<&T> {
        self.active.as_ref()
    }

    pub fn active_mut(&mut self) -> Option<&mut T> {
        self.active.as_mut()
    }

    pub fn finish(&mut self) -> Option<T> {
        let done = self.active.take();
        self.active = self.waiting.pop_front();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChoiceKind::*;

    fn kinds(spec: &PromptSpec) -> Vec<(ChoiceKind, bool)> {
        spec.choices.iter().map(|c| (c.kind, c.enabled)).collect()
    }

    #[test]
    fn project_open_one_file() {
        let s = open_prompt(true, 1);
        assert!(!s.direct);
        assert_eq!(kinds(&s), [(OpenInstead, true), (AddAsSegment, true)]);
    }

    #[test]
    fn project_open_several_files() {
        let s = open_prompt(true, 3);
        assert!(!s.direct);
        assert_eq!(
            kinds(&s),
            [
                (OpenAllAsSubsequent, true),
                (AddAllAsSubsequent, true),
                (MergeFiles, false)
            ]
        );
    }

    #[test]
    fn nothing_open_one_file_opens_directly() {
        let s = open_prompt(false, 1);
        assert!(s.direct);
        assert!(s.choices.is_empty());
    }

    #[test]
    fn nothing_open_several_files() {
        let s = open_prompt(false, 2);
        assert!(!s.direct);
        assert_eq!(
            kinds(&s),
            [(OpenAllAsSubsequent, true), (MergeFiles, false)]
        );
    }

    #[test]
    fn no_files_asks_nothing() {
        for open in [false, true] {
            let s = open_prompt(open, 0);
            assert!(!s.direct && s.choices.is_empty());
        }
    }

    #[test]
    fn merge_flag_enables_only_merge() {
        let s = open_prompt(true, 2).with_merge_available(true);
        assert!(s.choices.iter().all(|c| c.enabled));
    }

    #[test]
    fn commands_per_choice() {
        let f = vec![PathBuf::from("a.mp4")];
        assert!(matches!(OpenInstead.command(f.clone()), Some(UiCommand::OpenMedia(v)) if v == f));
        assert!(matches!(
            OpenAllAsSubsequent.command(f.clone()),
            Some(UiCommand::OpenMedia(_))
        ));
        assert!(matches!(
            AddAsSegment.command(f.clone()),
            Some(UiCommand::AddMedia(_))
        ));
        assert!(matches!(
            AddAllAsSubsequent.command(f.clone()),
            Some(UiCommand::AddMedia(_))
        ));
        assert!(MergeFiles.command(f).is_none());
    }

    #[test]
    fn choice_codes_are_distinct() {
        let all = [
            OpenInstead,
            AddAsSegment,
            OpenAllAsSubsequent,
            AddAllAsSubsequent,
            MergeFiles,
        ];
        let mut codes: Vec<i32> = all.iter().map(|k| k.code()).collect();
        codes.dedup();
        assert_eq!(codes.len(), 5);
    }

    #[test]
    fn burst_collects_files_within_quiet_period() {
        let ms = Duration::from_millis;
        let mut b = DropBurst::new(DropBurst::QUIET);
        b.push("a".into(), ms(1000));
        b.push("b".into(), ms(1060));
        b.push("c".into(), ms(1120));
        assert_eq!(b.take_ready(ms(1200)), None);
        assert_eq!(b.take_ready(ms(1269)), None);
        let got = b.take_ready(ms(1270)).unwrap();
        assert_eq!(got, vec![PathBuf::from("a"), "b".into(), "c".into()]);
        assert!(!b.is_pending());
        assert_eq!(b.take_ready(ms(5000)), None);
    }

    #[test]
    fn burst_separates_distant_drops() {
        let ms = Duration::from_millis;
        let mut b = DropBurst::new(DropBurst::QUIET);
        b.push("a".into(), ms(0));
        assert_eq!(b.take_ready(ms(200)).unwrap().len(), 1);
        b.push("b".into(), ms(300));
        assert_eq!(b.take_ready(ms(500)).unwrap(), vec![PathBuf::from("b")]);
    }

    #[test]
    fn modal_queue_serialises_in_order() {
        let mut q = ModalQueue::default();
        assert_eq!(q.push("a"), Pushed::Shown);
        assert_eq!(q.push("b"), Pushed::Queued);
        assert_eq!(q.push("c"), Pushed::Queued);
        assert_eq!(q.active(), Some(&"a"));
        assert_eq!(q.finish(), Some("a"));
        assert_eq!(q.active(), Some(&"b"));
        assert_eq!(q.finish(), Some("b"));
        assert_eq!(q.active(), Some(&"c"));
        assert_eq!(q.finish(), Some("c"));
        assert_eq!(q.active(), None);
        assert_eq!(q.finish(), None);
    }

    #[test]
    fn modal_queue_is_capped() {
        let mut q = ModalQueue::default();
        q.push(0);
        for i in 1..=ModalQueue::<i32>::CAP {
            assert_eq!(q.push(i as i32), Pushed::Queued);
        }
        assert_eq!(q.push(99), Pushed::Dropped);
    }

    #[test]
    fn next_enabled_skips_disabled_and_wraps() {
        let spec = open_prompt(true, 2);
        assert_eq!(next_enabled(&spec.choices, 0, 1), 1);
        assert_eq!(next_enabled(&spec.choices, 1, 1), 0);
        assert_eq!(next_enabled(&spec.choices, 0, -1), 1);
        let single = open_prompt(false, 2);
        assert_eq!(next_enabled(&single.choices, 0, 1), 0);
        assert_eq!(next_enabled(&[], 0, 1), 0);
    }
}
