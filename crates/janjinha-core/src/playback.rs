//! What reaches a viewer's video decoder when frames arrive faster than it
//! drains them (a burst after a network stall, a slow decoder).

use std::time::Duration;

/// Admits compressed video frames into the decoder's queue.
pub struct DecodeGate {
    max_backlog: Duration,
    /// A delta of the current GOP was dropped, so the rest cannot decode.
    waiting_for_keyframe: bool,
}

impl DecodeGate {
    pub fn new(max_backlog: Duration) -> Self {
        Self {
            max_backlog,
            waiting_for_keyframe: false,
        }
    }

    /// Whether to queue a frame for decoding, given how much media is already
    /// waiting in front of the decoder.
    pub fn admit(&mut self, keyframe: bool, backlog: Duration) -> bool {
        if keyframe {
            self.waiting_for_keyframe = false;
            return true;
        }
        if backlog >= self.max_backlog {
            self.waiting_for_keyframe = true;
        }
        !self.waiting_for_keyframe
    }
}
