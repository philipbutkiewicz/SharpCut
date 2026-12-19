use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use sharpcut_engine::MessageKey;
use sharpcut_engine::TIMELINE_BASE;
use sharpcut_engine::player::Event;
use sharpcut_engine::session::{SessionEvent, UiCommand};
use sharpcut_media::{AudioTrackInfo, Timestamp};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use super::state;
use crate::app::AppHandle;
use crate::ui_bridge::{format_time, parse_time};
use crate::{AudioTrackRow, MainWindow};

const SPEED_RANGE: std::ops::RangeInclusive<f64> = 0.25..=4.0;
const VOLUME_INTERVAL: Duration = Duration::from_millis(30);

thread_local! {
    /// The track the project remembers, told before the file is open.
    static TRACK: Cell<Option<usize>> = const { Cell::new(None) };
    static SPEEDS: Cell<(f64, f64)> = const { Cell::new((1.0, 1.0)) };
}

fn speeds_after_send(speeds: (f64, f64), v: f64) -> (f64, f64) {
    (v, speeds.0)
}

fn track_row(position: usize, t: &AudioTrackInfo) -> AudioTrackRow {
    let khz = f64::from(t.sample_rate) / 1000.0;
    let khz_text = if t.sample_rate == 0 {
        String::new()
    } else {
        format!("{khz:.1}").trim_end_matches(".0").to_string()
    };
    AudioTrackRow {
        index: position as i32,
        channels: i32::from(t.channels),
        sample_rate_khz: khz_text.into(),
        language: t.language.clone().unwrap_or_default().into(),
        is_default: t.default,
    }
}

fn default_track(tracks: &[AudioTrackInfo]) -> usize {
    tracks.iter().position(|t| t.default).unwrap_or(0)
}

fn parse_speed(text: &str) -> Option<f64> {
    let t = text.trim().trim_end_matches(['x', 'X']).replace(',', ".");
    let v: f64 = t.parse().ok()?;
    SPEED_RANGE.contains(&v).then_some(v)
}

fn custom_speed_command(text: &str) -> Option<UiCommand> {
    parse_speed(text).map(UiCommand::SetSpeed)
}

fn go_to_command(text: &str) -> Option<UiCommand> {
    parse_time(text).map(UiCommand::GoTo)
}

fn step_command(forward: bool) -> UiCommand {
    UiCommand::Step { forward }
}

fn volume_command(v: f32) -> UiCommand {
    UiCommand::SetVolume(if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) })
}

fn mute_command(muted: bool) -> UiCommand {
    UiCommand::SetMuted(muted)
}

fn audio_track_command(index: i32) -> Option<UiCommand> {
    usize::try_from(index).ok().map(UiCommand::SetAudioTrack)
}

fn speed_command(v: f32) -> Option<UiCommand> {
    let v = f64::from(v);
    SPEED_RANGE.contains(&v).then_some(UiCommand::SetSpeed(v))
}

/// At most one send per interval; the newest value is held back and must be flushed by a timer.
struct Throttle {
    interval: Duration,
    last_sent: Option<Instant>,
    pending: Option<f32>,
}

impl Throttle {
    fn new(interval: Duration) -> Throttle {
        Throttle {
            interval,
            last_sent: None,
            pending: None,
        }
    }

    fn push(&mut self, now: Instant, v: f32) -> Option<f32> {
        match self.last_sent {
            Some(t) if now.duration_since(t) < self.interval => {
                self.pending = Some(v);
                None
            }
            _ => {
                self.last_sent = Some(now);
                self.pending = None;
                Some(v)
            }
        }
    }

    fn flush(&mut self, now: Instant) -> Option<f32> {
        let v = self.pending.take()?;
        self.last_sent = Some(now);
        Some(v)
    }
}

fn accept_speed(win: &MainWindow, app: &AppHandle, cmd: Option<UiCommand>) -> bool {
    let Some(cmd @ UiCommand::SetSpeed(v)) = cmd else {
        return false;
    };
    app.send(cmd);
    SPEEDS.set(speeds_after_send(SPEEDS.get(), v));
    state(win).set_speed(v as f32);
    true
}

#[derive(Clone, Copy)]
enum SegmentNav {
    Start,
    End,
}

fn send_segment_nav(app: &AppHandle, kind: SegmentNav) {
    app.send(match kind {
        SegmentNav::Start => UiCommand::GoToSegmentStart,
        SegmentNav::End => UiCommand::GoToSegmentEnd,
    });
}

pub fn bind_transport(win: &MainWindow, app: &AppHandle) {
    let s = state(win);
    let a = app.clone();
    s.on_play_pause(move || a.send(UiCommand::TogglePause));
    let a = app.clone();
    s.on_step(move |forward| a.send(step_command(forward)));
    let a = app.clone();
    s.on_prev_cut(move || a.send(UiCommand::PrevCut));
    let a = app.clone();
    s.on_next_cut(move || a.send(UiCommand::NextCut));
    let a = app.clone();
    s.on_go_to_segment_start(move || send_segment_nav(&a, SegmentNav::Start));
    let a = app.clone();
    s.on_go_to_segment_end(move || send_segment_nav(&a, SegmentNav::End));
    let a = app.clone();
    s.on_go_to_start(move || a.send(UiCommand::GoToStart));
    let a = app.clone();
    s.on_go_to_end(move || a.send(UiCommand::GoToEnd));
    let a = app.clone();
    let w = win.as_weak();
    s.on_set_speed(move |v| {
        if let Some(w) = w.upgrade() {
            accept_speed(&w, &a, speed_command(v));
        }
    });

    let throttle = Rc::new(RefCell::new(Throttle::new(VOLUME_INTERVAL)));
    let timer = Rc::new(Timer::default());
    let a = app.clone();
    let w = win.as_weak();
    s.on_set_volume(move |v| {
        let UiCommand::SetVolume(v) = volume_command(v) else {
            return;
        };
        if let Some(w) = w.upgrade() {
            state(&w).set_volume(v);
        }
        if let Some(v) = throttle.borrow_mut().push(Instant::now(), v) {
            a.send(UiCommand::SetVolume(v));
        } else if !timer.running() {
            let (a, throttle) = (a.clone(), throttle.clone());
            timer.start(TimerMode::SingleShot, VOLUME_INTERVAL, move || {
                if let Some(v) = throttle.borrow_mut().flush(Instant::now()) {
                    a.send(UiCommand::SetVolume(v));
                }
            });
        }
    });
    let a = app.clone();
    let w = win.as_weak();
    s.on_toggle_mute(move || {
        let Some(w) = w.upgrade() else { return };
        let muted = !state(&w).get_muted();
        state(&w).set_muted(muted);
        a.send(mute_command(muted));
    });
    let a = app.clone();
    let w = win.as_weak();
    s.on_set_audio_track(move |i| {
        let Some(cmd) = audio_track_command(i) else {
            return;
        };
        if let Some(w) = w.upgrade() {
            TRACK.set(usize::try_from(i).ok());
            state(&w).set_selected_audio_track(i);
            super::previews::audio_track(i.max(0) as usize);
        }
        a.send(cmd);
    });
    let a = app.clone();
    s.on_go_to_time(move |text| match go_to_command(&text) {
        Some(cmd) => {
            a.send(cmd);
            true
        }
        None => false,
    });
    let a = app.clone();
    let w = win.as_weak();
    s.on_set_custom_speed(move |text| {
        w.upgrade()
            .is_some_and(|w| accept_speed(&w, &a, custom_speed_command(&text)))
    });
}

fn show_speed(s: &crate::AppState, to: f64) {
    s.set_speed(to as f32);
    s.set_speed_reset_token(s.get_speed_reset_token().wrapping_add(1));
}

fn reset_speed(s: &crate::AppState, to: f64) {
    SPEEDS.set((to, to));
    s.set_speed(to as f32);
    s.set_speed_reset_token(s.get_speed_reset_token().wrapping_add(1));
}

pub fn on_event(win: &MainWindow, event: &SessionEvent) {
    let s = state(win);
    match event {
        SessionEvent::ProjectState(info) if info.clips.is_empty() => {
            TRACK.set(None);
            s.set_playing(false);
            s.set_position_text(format_time(Timestamp::new(0, TIMELINE_BASE)).into());
            s.set_duration_text(format_time(Timestamp::new(0, TIMELINE_BASE)).into());
            s.set_audio_tracks(ModelRc::new(VecModel::from(Vec::new())));
        }
        SessionEvent::ProjectState(info) => TRACK.set(info.audio_track),
        SessionEvent::Player(Event::PlaylistChanged(spans)) => {
            if let Some(total) = spans.last().map(|c| c.offset.pts + c.duration.pts) {
                let end = Timestamp::new(total, TIMELINE_BASE);
                s.set_duration_text(format_time(end).into());
            }
        }
        SessionEvent::Player(Event::Opened(spans)) => {
            let total = spans.last().map(|c| c.offset.pts + c.duration.pts);
            if let Some(total) = total {
                let end = Timestamp::new(total, TIMELINE_BASE);
                s.set_duration_text(format_time(end).into());
            }
            reset_speed(&s, 1.0);
            let tracks = spans
                .first()
                .map(|c| c.info.audio_tracks.as_slice())
                .unwrap_or_default();
            let rows: Vec<AudioTrackRow> = tracks
                .iter()
                .enumerate()
                .map(|(i, t)| track_row(i, t))
                .collect();
            s.set_audio_tracks(ModelRc::new(VecModel::from(rows)));
            let remembered = TRACK.get().filter(|&n| n < tracks.len());
            s.set_selected_audio_track(remembered.unwrap_or_else(|| default_track(tracks)) as i32);
        }
        SessionEvent::Rejected(MessageKey::MediaBadSpeed)
        | SessionEvent::Player(Event::Error(MessageKey::MediaBadSpeed)) => {
            let (_, previous) = SPEEDS.get();
            SPEEDS.set((previous, previous));
            show_speed(&s, previous);
        }
        SessionEvent::Player(Event::Clock { position, playing }) => {
            s.set_playing(*playing);
            if !playing {
                super::timeline::playback_stopped(win);
            }
            s.set_position_text(format_time(*position).into());
        }
        SessionEvent::SettingsChanged(settings) => {
            s.set_volume(settings.volume);
            s.set_muted(settings.muted);
        }
        SessionEvent::Player(Event::Ended) => {
            s.set_playing(false);
            super::timeline::playback_stopped(win);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(channels: u16, rate: u32, lang: Option<&str>, default: bool) -> AudioTrackInfo {
        AudioTrackInfo {
            index: 1,
            codec: "aac".into(),
            channels,
            sample_rate: rate,
            language: lang.map(String::from),
            default,
        }
    }

    #[test]
    fn rows_carry_structured_track_data() {
        let r = track_row(1, &track(2, 48000, Some("eng"), true));
        assert_eq!(r.index, 1);
        assert_eq!(r.channels, 2);
        assert_eq!(r.sample_rate_khz, "48");
        assert_eq!(r.language, "eng");
        assert!(r.is_default);
        let r = track_row(0, &track(6, 44100, None, false));
        assert_eq!(r.sample_rate_khz, "44.1");
        assert_eq!(r.language, "");
        assert_eq!(track_row(0, &track(2, 0, None, false)).sample_rate_khz, "");
    }

    #[test]
    fn simple_commands_map_exactly() {
        assert!(matches!(
            step_command(true),
            UiCommand::Step { forward: true }
        ));
        assert!(matches!(
            step_command(false),
            UiCommand::Step { forward: false }
        ));
        assert!(matches!(mute_command(true), UiCommand::SetMuted(true)));
        assert!(matches!(volume_command(1.5), UiCommand::SetVolume(v) if v == 1.0));
        assert!(matches!(volume_command(-1.0), UiCommand::SetVolume(v) if v == 0.0));
        assert!(matches!(volume_command(f32::NAN), UiCommand::SetVolume(v) if v == 0.0));
        assert!(matches!(volume_command(0.4), UiCommand::SetVolume(v) if v == 0.4));
        assert!(matches!(
            audio_track_command(1),
            Some(UiCommand::SetAudioTrack(1))
        ));
        assert!(audio_track_command(-1).is_none());
        assert!(matches!(speed_command(2.0), Some(UiCommand::SetSpeed(v)) if v == 2.0));
        assert!(speed_command(8.0).is_none());
    }

    #[test]
    fn speeds_remember_the_previous_value() {
        assert_eq!(speeds_after_send((1.0, 1.0), 2.0), (2.0, 1.0));
        assert_eq!(speeds_after_send((2.0, 1.0), 1.25), (1.25, 2.0));
    }

    #[test]
    fn throttle_sends_first_then_holds_and_flushes_the_last_value() {
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut t = Throttle::new(Duration::from_millis(30));
        assert_eq!(t.push(ms(0), 0.1), Some(0.1));
        assert_eq!(t.push(ms(10), 0.2), None);
        assert_eq!(t.push(ms(20), 0.3), None);
        assert_eq!(t.flush(ms(30)), Some(0.3));
        assert_eq!(t.flush(ms(31)), None);
        assert_eq!(t.push(ms(40), 0.4), None);
        assert_eq!(t.push(ms(70), 0.5), Some(0.5));
        assert_eq!(t.flush(ms(80)), None);
    }

    #[test]
    fn default_track_prefers_flag_then_first() {
        let t = [track(2, 48000, None, false), track(2, 48000, None, true)];
        assert_eq!(default_track(&t), 1);
        assert_eq!(default_track(&t[..1]), 0);
        assert_eq!(default_track(&[]), 0);
    }

    #[test]
    fn speed_is_validated_to_range() {
        for (s, want) in [
            ("1.5", 1.5),
            ("0.25", 0.25),
            ("4", 4.0),
            (" 2x ", 2.0),
            ("1,25", 1.25),
        ] {
            assert_eq!(parse_speed(s), Some(want), "{s}");
        }
        for s in ["0.24", "4.01", "0", "-1", "abc", "", "nan", "inf"] {
            assert_eq!(parse_speed(s), None, "{s}");
        }
    }

    #[test]
    fn custom_speed_maps_to_set_speed() {
        assert!(matches!(custom_speed_command("3"), Some(UiCommand::SetSpeed(v)) if v == 3.0));
        assert!(custom_speed_command("9").is_none());
    }

    #[test]
    fn typed_time_maps_to_exact_goto_or_nothing() {
        match go_to_command("1:02.04") {
            Some(UiCommand::GoTo(t)) => {
                assert_eq!(t, Timestamp::new(62_040_000, TIMELINE_BASE));
            }
            other => panic!("{other:?}"),
        }
        assert!(go_to_command("abc").is_none());
        assert!(go_to_command("-5").is_none());
    }
}
