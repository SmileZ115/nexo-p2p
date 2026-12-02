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
