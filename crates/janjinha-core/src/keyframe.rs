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
    /// A keyframe was forced too recently; nothing to do now.
    Pending,
}

pub struct KeyframePacer {
    min_interval: Duration,
    last_keyframe: Option<Instant>,
}

impl KeyframePacer {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval,
            last_keyframe: None,
        }
    }

    /// A viewer (or the sender) needs a keyframe.
    pub fn request(&mut self, now: Instant) -> Request {
        if self
            .last_keyframe
            .is_some_and(|last| now.saturating_duration_since(last) < self.min_interval)
        {
            return Request::Pending;
        }
        self.last_keyframe = Some(now);
        Request::Force
    }
}
