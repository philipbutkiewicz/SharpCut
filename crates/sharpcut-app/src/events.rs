use std::sync::{Arc, Mutex};

use sharpcut_engine::player::Event;
use sharpcut_engine::session::SessionEvent;

#[derive(Default)]
pub struct Coalescer {
    pending: Vec<SessionEvent>,
    scheduled: bool,
}

fn is_clock(e: &SessionEvent) -> bool {
    matches!(e, SessionEvent::Player(Event::Clock { .. }))
}

impl Coalescer {
    /// True when the caller must schedule a drain: false means one is already queued.
    /// A new Clock event replaces older ones; everything else keeps its order.
    pub fn push(&mut self, event: SessionEvent) -> bool {
        if is_clock(&event) {
            self.pending.retain(|e| !is_clock(e));
        }
        self.pending.push(event);
        !std::mem::replace(&mut self.scheduled, true)
    }

    pub fn take(&mut self) -> Vec<SessionEvent> {
        self.scheduled = false;
        std::mem::take(&mut self.pending)
    }
}

pub type Dispatch = Box<dyn FnOnce() + Send>;

/// The returned callback never blocks: it queues the event and, if no drain is pending,
/// asks `dispatch` to run one, so `handler` sees at most one Clock event per UI turn.
pub fn forwarder(
    dispatch: impl Fn(Dispatch) + Send + Sync + 'static,
    handler: impl Fn(SessionEvent) + Send + Sync + 'static,
) -> Box<dyn Fn(SessionEvent) + Send + Sync> {
    let state = Arc::new(Mutex::new(Coalescer::default()));
    let handler = Arc::new(handler);
    Box::new(move |event| {
        if !state.lock().unwrap().push(event) {
            return;
        }
        let state = state.clone();
        let handler = handler.clone();
        dispatch(Box::new(move || {
            let batch = state.lock().unwrap().take();
            for e in batch {
                handler(e);
            }
        }));
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sharpcut_engine::MessageKey;
    use sharpcut_media::{Rational, Timestamp};

    fn clock(us: i64) -> SessionEvent {
        SessionEvent::Player(Event::Clock {
            position: Timestamp::new(us, Rational::new(1, 1_000_000)),
            playing: true,
        })
    }

    fn pos(e: &SessionEvent) -> i64 {
        match e {
            SessionEvent::Player(Event::Clock { position, .. }) => position.pts,
            _ => panic!("not a clock event"),
        }
    }

    #[test]
    fn clock_events_collapse_to_the_latest() {
        let mut c = Coalescer::default();
        for i in 1..=50 {
            c.push(clock(i));
        }
        let out = c.take();
        assert_eq!(out.len(), 1);
        assert_eq!(pos(&out[0]), 50);
    }

    #[test]
    fn other_events_pass_in_order_and_none_are_lost() {
        let mut c = Coalescer::default();
        c.push(SessionEvent::Rejected(MessageKey::EditNoVideo));
        c.push(clock(1));
        c.push(SessionEvent::Rejected(MessageKey::EditNothingSelected));
        c.push(clock(2));
        c.push(SessionEvent::Player(Event::Ended));
        let out = c.take();
        assert_eq!(out.len(), 4);
        assert!(matches!(
            out[0],
            SessionEvent::Rejected(MessageKey::EditNoVideo)
        ));
        assert!(matches!(
            out[1],
            SessionEvent::Rejected(MessageKey::EditNothingSelected)
        ));
        assert_eq!(pos(&out[2]), 2);
        assert!(matches!(out[3], SessionEvent::Player(Event::Ended)));
    }

    #[test]
    fn only_the_first_push_after_a_drain_asks_for_scheduling() {
        let mut c = Coalescer::default();
        assert!(c.push(clock(1)));
        assert!(!c.push(clock(2)));
        assert!(!c.push(SessionEvent::Player(Event::Ended)));
        c.take();
        assert!(c.push(clock(3)));
    }

    #[test]
    fn forwarder_delivers_through_dispatch_in_order() {
        use std::sync::{Arc, Mutex};
        let seen = Arc::new(Mutex::new(Vec::new()));
        let queue: Arc<Mutex<Vec<Dispatch>>> = Arc::default();
        let q = queue.clone();
        let s = seen.clone();
        let f = forwarder(
            move |job| q.lock().unwrap().push(job),
            move |e| s.lock().unwrap().push(e),
        );
        f(clock(1));
        f(clock(2));
        f(SessionEvent::Player(Event::Ended));
        assert_eq!(queue.lock().unwrap().len(), 1);
        let job = queue.lock().unwrap().remove(0);
        job();
        assert_eq!(seen.lock().unwrap().len(), 2);
        f(clock(3));
        assert_eq!(queue.lock().unwrap().len(), 1);
    }
}
