//! Forced keyframes are paced per broadcast, however many viewers ask.

use std::time::{Duration, Instant};

use janjinha_core::keyframe::{KeyframePacer, Request};

const MIN_INTERVAL: Duration = Duration::from_secs(1);

fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

#[test]
fn eight_viewers_asking_at_once_force_a_single_keyframe() {
    let t0 = Instant::now();
    let mut pacer = KeyframePacer::new(MIN_INTERVAL);

    let forced = (0..8)
        .filter(|&viewer| pacer.request(t0 + ms(viewer * 7)) == Request::Force)
        .count();

    assert_eq!(forced, 1);
}

#[test]
fn a_request_during_the_cooldown_is_deferred_not_dropped() {
    let t0 = Instant::now();
    let mut pacer = KeyframePacer::new(MIN_INTERVAL);
    assert_eq!(pacer.request(t0), Request::Force);

    assert_eq!(pacer.request(t0 + ms(200)), Request::Wait(ms(800)));
    assert_eq!(pacer.request(t0 + ms(400)), Request::Pending, "already scheduled");

    assert!(!pacer.poll(t0 + ms(900)), "not due yet");
    assert!(pacer.poll(t0 + ms(1_000)), "due: force it now");
    assert!(!pacer.poll(t0 + ms(1_100)), "served only once");
}

#[test]
fn a_keyframe_the_encoder_made_on_its_own_answers_waiting_viewers() {
    let t0 = Instant::now();
    let mut pacer = KeyframePacer::new(MIN_INTERVAL);
    assert_eq!(pacer.request(t0), Request::Force);
    assert_eq!(pacer.request(t0 + ms(300)), Request::Wait(ms(700)));

    pacer.keyframe_produced(t0 + ms(600)); // the encoder's own GOP boundary

    assert!(!pacer.poll(t0 + ms(1_000)), "already answered");
}

#[test]
fn a_viewer_joining_right_after_a_natural_keyframe_gets_one_immediately() {
    let t0 = Instant::now();
    let mut pacer = KeyframePacer::new(MIN_INTERVAL);
    pacer.keyframe_produced(t0); // the encoder's own GOP boundary

    // Only forced keyframes are paced: the joiner must not wait a whole GOP.
    assert_eq!(pacer.request(t0 + ms(100)), Request::Force);
}
