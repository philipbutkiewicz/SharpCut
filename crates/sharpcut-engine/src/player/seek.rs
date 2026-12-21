use sharpcut_media::{Rational, Timestamp};

use super::Item;
use super::sync::{Gate, GateState, Queue};

const MICROS: Rational = Rational::new(1, 1_000_000);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GoalKind {
    Exact,
    /// The first frame decoded after the keyframe at or before the target.
    Scrub,
    /// The last frame before the target, for stepping back without an index.
    Before,
}

/// What the video thread must present for the current seek generation.
#[derive(Clone, Copy, Debug)]
pub(super) struct Goal {
    pub generation: u64,
    /// Timeline time.
    pub target: Timestamp,
    pub kind: GoalKind,
    /// Bumped when a forward step moves the target inside one generation.
    pub serial: u64,
    /// How far before the target the demuxer was sent, in microseconds.
    pub back: i64,
    /// The video thread holds the frame at `target` already.
    pub cached: bool,
}

/// Queues are cleared before the generation changes. The other order lets the
/// demuxer push the first item of the new generation, which the clear then
/// throws away. Stale items that land after the clear are dropped by the
/// generation check instead.
pub(super) fn publish_seek<R>(
    video_q: &Queue<Item>,
    audio_q: &Queue<Item>,
    gate: &Gate,
    f: impl FnOnce(&mut GateState) -> R,
) -> R {
    video_q.clear();
    audio_q.clear();
    gate.update(f)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepPlan {
    Nothing,
    /// Present the first frame at or after this time.
    To(Timestamp),
    /// No frame list yet: present the last frame before this time.
    Before(Timestamp),
}

/// Without a frame list the decoder stays inside one clip, so a step that leaves it has to be
/// seen beforehand: from the frame at `at` of a clip spanning `start..end`, all in microseconds.
pub(super) fn leaves_clip(at: i64, (start, end): (i64, i64), period: i64, forward: bool) -> bool {
    if forward {
        end > start && end - at <= period + period / 2
    } else {
        at - start <= period / 2
    }
}

/// `at` is the frame on screen. Without a frame list, forward steps ask for
/// the first frame after `at`, which cannot tell whether one exists.
pub(super) fn plan_step(frames: Option<&[Timestamp]>, at: Timestamp, forward: bool) -> StepPlan {
    match (frames, forward) {
        (Some(list), true) => {
            let i = list.partition_point(|&t| t <= at);
            list.get(i).map_or(StepPlan::Nothing, |&t| StepPlan::To(t))
        }
        (Some(list), false) => {
            let i = list.partition_point(|&t| t < at);
            if i == 0 {
                StepPlan::Nothing
            } else {
                StepPlan::To(list[i - 1])
            }
        }
        (None, true) => StepPlan::To(Timestamp::new(at.rescale(MICROS).pts + 1, MICROS)),
        (None, false) => StepPlan::Before(at),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TB: Rational = Rational::new(1, 1000);

    fn t(v: i64) -> Timestamp {
        Timestamp::new(v, TB)
    }

    fn list() -> Vec<Timestamp> {
        [0, 40, 120, 160].iter().map(|&v| t(v)).collect()
    }

    fn items() -> Queue<Item> {
        let q = Queue::new(8);
        for generation in 0..3 {
            q.push_wait(
                Item::Eof {
                    generation,
                    clip: 0,
                },
                8,
                std::time::Duration::ZERO,
            );
        }
        q
    }

    #[test]
    fn queues_are_empty_when_the_new_generation_becomes_visible() {
        let (video, audio) = (items(), items());
        let gate = Gate::new(1, 1);
        let (v, a) = publish_seek(&video, &audio, &gate, |g| {
            g.seek_gen += 1;
            (video.len(), audio.len())
        });
        assert_eq!((v, a), (0, 0));
        assert_eq!(gate.snapshot().seek_gen, 2);
    }

    #[test]
    fn items_pushed_after_publication_survive() {
        let (video, audio) = (items(), items());
        let gate = Gate::new(1, 1);
        publish_seek(&video, &audio, &gate, |g| g.seek_gen += 1);
        video.push_wait(
            Item::Eof {
                generation: 2,
                clip: 0,
            },
            8,
            std::time::Duration::ZERO,
        );
        assert_eq!(video.len(), 1);
    }

    #[test]
    fn stepping_with_a_frame_list_follows_the_list() {
        let l = list();
        assert_eq!(plan_step(Some(&l), t(40), true), StepPlan::To(t(120)));
        assert_eq!(plan_step(Some(&l), t(40), false), StepPlan::To(t(0)));
        assert_eq!(plan_step(Some(&l), t(160), true), StepPlan::Nothing);
        assert_eq!(plan_step(Some(&l), t(0), false), StepPlan::Nothing);
        assert_eq!(plan_step(Some(&l), t(130), true), StepPlan::To(t(160)));
        assert_eq!(plan_step(Some(&l), t(130), false), StepPlan::To(t(120)));
    }

    #[test]
    fn a_step_leaves_a_clip_only_from_its_first_and_last_frame() {
        let clip = (6_000_000, 6_120_000);
        let leaves = |at, forward| leaves_clip(at, clip, 40_000, forward);
        assert!(leaves(6_080_000, true));
        assert!(!leaves(6_040_000, true));
        assert!(leaves(6_000_000, false));
        assert!(!leaves(6_040_000, false));
        assert!(!leaves_clip(0, (0, 0), 40_000, true), "unknown length");
    }

    #[test]
    fn stepping_without_a_frame_list_falls_back_to_time_goals() {
        match plan_step(None, t(40), true) {
            StepPlan::To(x) => {
                assert!(x > t(40) && x < t(41));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(plan_step(None, t(40), false), StepPlan::Before(t(40)));
    }
}
