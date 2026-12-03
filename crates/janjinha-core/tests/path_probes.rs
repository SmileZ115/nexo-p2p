//! Friend forwarding can only route a viewer through a friend whose path to
//! that viewer the room knows, and the room only knew the paths of media
//! connections: two friends who watched neither each other nor the same
//! broadcast through each other had no known path, so a viewer stuck on the
//! relay could not be forwarded by a friend one hop away. Every app now keeps
//! one idle probe connection to each room member that takes probes, and these
//! tests pin down to whom, and how often it tries again.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use janjinha_core::probe::Prober;

fn set(ids: &[u8]) -> BTreeSet<u8> {
    ids.iter().copied().collect()
}

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

#[test]
fn only_the_lower_id_of_a_pair_dials() {
    let now = Instant::now();
    let room = set(&[1, 2, 3]);

    assert_eq!(Prober::default().wanted(now, &1, &room), set(&[2, 3]));
    assert_eq!(Prober::default().wanted(now, &2, &room), set(&[3]));
    assert_eq!(Prober::default().wanted(now, &3, &room), set(&[]));
}

#[test]
fn a_member_that_does_not_take_probes_is_never_dialed() {
    let now = Instant::now();
    // Member 2 runs an older version: its report says nothing about probes.
    let room = set(&[1, 3]);

    assert_eq!(Prober::default().wanted(now, &1, &room), set(&[3]));
}

#[test]
fn an_app_that_cannot_be_reached_dials_every_member_that_takes_probes() {
    let now = Instant::now();
    // This app (3) has no relay to be reached at yet, so nobody dials it.
    let room = set(&[1, 2]);

    assert_eq!(Prober::default().wanted(now, &3, &room), set(&[1, 2]));
}

#[test]
fn a_failed_probe_waits_30_s_then_twice_as_long_each_time_up_to_8_min() {
    let start = Instant::now();
    let room = set(&[1, 2]);
    let mut prober = Prober::default();
    let mut now = start;

    for wait in [30, 60, 120, 240, 480, 480] {
        assert_eq!(prober.wanted(now, &1, &room), set(&[2]));
        prober.ended(&2, now, Duration::ZERO);

        assert_eq!(
            prober.wanted(now + secs(wait) - secs(1), &1, &room),
            set(&[]),
            "still waiting {wait} s after a failure"
        );
        now += secs(wait);
    }
    assert_eq!(prober.wanted(now, &1, &room), set(&[2]));
}

#[test]
fn a_probe_that_held_for_minutes_reopens_at_once_and_forgets_its_failures() {
    let start = Instant::now();
    let room = set(&[1, 2]);
    let mut prober = Prober::default();

    prober.ended(&2, start, Duration::ZERO);
    prober.ended(&2, start + secs(30), Duration::ZERO);
    let reopened = start + secs(90);
    assert_eq!(prober.wanted(reopened, &1, &room), set(&[2]));

    let closed = reopened + secs(300);
    prober.ended(&2, closed, secs(300));
    assert_eq!(prober.wanted(closed, &1, &room), set(&[2]));

    prober.ended(&2, closed, Duration::ZERO);
    assert_eq!(prober.wanted(closed + secs(29), &1, &room), set(&[]));
    assert_eq!(prober.wanted(closed + secs(30), &1, &room), set(&[2]));
}

#[test]
fn a_member_that_leaves_and_comes_back_is_dialed_at_once() {
    let start = Instant::now();
    let mut prober = Prober::default();

    for _ in 0..4 {
        prober.ended(&2, start, Duration::ZERO);
    }
    assert_eq!(prober.wanted(start + secs(1), &1, &set(&[1])), set(&[]));

    assert_eq!(
        prober.wanted(start + secs(2), &1, &set(&[1, 2])),
        set(&[2])
    );
}
