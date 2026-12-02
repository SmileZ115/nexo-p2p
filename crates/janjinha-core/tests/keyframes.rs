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
