//! In a process of its own: a renderer's failure concerns every decoder.
#[path = "../../sharpcut-media/tests/support/mod.rs"]
mod samples;
mod support;

use std::time::Duration;

use samples::{Sample, generate};
use sharpcut_engine::messages::MessageKey;
use sharpcut_engine::player::{Command, Event, Player, PlayerSettings};
use support::{EventLog, RecordingSink, SharedNull, wait_until};

const WAIT: Duration = Duration::from_secs(10);

/// The sink took the frame and could not draw it, which it learns only afterwards.
#[test]
fn a_picture_the_renderer_cannot_draw_comes_again_from_software() {
    #[cfg(target_os = "linux")]
    if !samples::register_renderer(true) {
        eprintln!("SKIPPED a_picture_the_renderer_cannot_draw_comes_again: no VAAPI device");
        return;
    }
    let s = generate(Sample::AvH264);
    let (sink, log) = (RecordingSink::new(), EventLog::default());
    let player = Player::new(sink.clone(), Box::new(SharedNull::new()), log.callback());
    sink.attach(player.clock());
    player.send(Command::Open {
        clips: vec![s.path.clone()],
        settings: PlayerSettings::default(),
    });
    assert!(wait_until(WAIT, || sink.len() == 1));
    if sink.frames()[0].height.is_some() {
        eprintln!("SKIPPED a_picture_the_renderer_cannot_draw_comes_again: no hardware decoder");
        return;
    }
    sharpcut_media::hw::renderer_failed();
    assert!(wait_until(WAIT, || sink.len() == 2), "the picture stays");
    let frames = sink.frames();
    assert_eq!(frames[1].pts, frames[0].pts);
    assert!(frames[1].height.is_some(), "still from the hardware");
    player.send(Command::Play);
    assert!(wait_until(WAIT, || sink.len() > 12));
    assert!(sink.frames()[2..].iter().all(|f| f.height.is_some()));
    let notices = log.all();
    let fallbacks = notices
        .iter()
        .filter(|e| matches!(e, Event::Notice(MessageKey::PlayerHwFallback)));
    assert_eq!(fallbacks.count(), 1);
    assert!(log.errors().is_empty());
}
