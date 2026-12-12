//! Server-time travel allowance for the pedestrian social lobby only.
use std::time::Instant;

#[derive(Default)]
pub(crate) struct Travel {
    last: Option<Instant>,
    credit: f32,
}

impl Travel {
    pub(crate) fn accept(&mut self, previous: [f32; 3], next: [f32; 3], now: Instant) -> bool {
        let horizontal = (next[0] - previous[0]).hypot(next[2] - previous[2]);
        // Server spawn and client ground height can differ. Never charge for the
        // vertical correction, and do not use a client-supplied frame clock.
        let elapsed = self.last.map_or(1.0, |last| now.duration_since(last).as_secs_f32());
        self.last = Some(now);
        self.credit = (self.credit + elapsed * 140.0).min(180.0);
        if horizontal > self.credit {
            return false;
        }
        self.credit -= horizontal;
        true
    }
}


