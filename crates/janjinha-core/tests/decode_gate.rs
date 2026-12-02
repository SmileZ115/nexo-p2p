//! A viewer drops late video only in ways the decoder can recover from.

use std::time::Duration;

use janjinha_core::playback::DecodeGate;

const MAX_BACKLOG: Duration = Duration::from_millis(350);
const BACKLOGGED: Duration = Duration::from_millis(500);

#[test]
fn a_backlogged_decoder_still_gets_every_keyframe() {
    let mut gate = DecodeGate::new(MAX_BACKLOG);

    assert!(!gate.admit(false, BACKLOGGED), "late deltas are dropped");
    assert!(gate.admit(true, BACKLOGGED), "keyframes always reach the decoder");
}

#[test]
fn after_a_dropped_delta_the_rest_of_its_gop_waits_for_the_next_keyframe() {
    let mut gate = DecodeGate::new(MAX_BACKLOG);
    assert!(!gate.admit(false, BACKLOGGED));

    // The backlog drained, but these deltas reference the dropped frame.
    assert!(!gate.admit(false, Duration::ZERO));
    assert!(!gate.admit(false, Duration::ZERO));

    assert!(gate.admit(true, Duration::ZERO), "a new GOP starts");
    assert!(gate.admit(false, Duration::ZERO));
}
