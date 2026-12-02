//! Paces forced keyframes (IDR frames) for one broadcast.
//!
//! Viewers ask for a keyframe when they join or lose data, and the sender asks
//! when a viewer's queue overflows. Each forced IDR is several times larger
//! than a delta frame, so unpaced requests from several viewers turn into a
//! bitrate spike exactly when the network is already congested.

use std::time::{Duration, Instant};

/// What the caller should do about a keyframe request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Force a keyframe now.
    Force,
    /// A keyframe was forced too recently: call `KeyframePacer::poll` after
    /// this delay, which forces it then.
    Wait(Duration),
    /// A deferred keyframe is already scheduled; nothing to do.
    Pending,
}

pub struct KeyframePacer {
    min_interval: Duration,
    last_forced: Option<Instant>,
    /// When the deferred request is due, if one is waiting.
    deferred_until: Option<Instant>,
}

impl KeyframePacer {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_forced: None,
            deferred_until: None,
        }
    }

    /// A viewer (or the sender) needs a keyframe.
    pub fn request(&mut self, now: Instant) -> Request {
        if self.deferred_until.is_some() {
            return Request::Pending;
        }
        match self.last_forced {
            Some(last) if now.saturating_duration_since(last) < self.min_interval => {
                let due = last + self.min_interval;
                self.deferred_until = Some(due);
                Request::Wait(due.saturating_duration_since(now))
            }
            _ => {
                self.last_forced = Some(now);
                Request::Force
            }
        }
    }

    /// The encoder emitted a keyframe (forced or at its own GOP boundary): it
    /// answers any waiting request. Only forced keyframes count towards the
    /// interval, so a viewer who joins just after a natural one is not kept
    /// waiting for a whole GOP.
    pub fn keyframe_produced(&mut self, _now: Instant) {
        self.deferred_until = None;
    }

    /// Whether the deferred request is due; if so, force a keyframe now.
    pub fn poll(&mut self, now: Instant) -> bool {
        match self.deferred_until {
            Some(due) if now >= due => {
                self.deferred_until = None;
                self.last_forced = Some(now);
                true
            }
            _ => false,
        }
    }
}
