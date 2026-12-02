//! How a broadcaster measures the share of video frames each viewer actually
//! receives. Group-level loss misses a path that only fits the start of every
//! GOP: the viewer gets the keyframe and a few deltas of each group, so no
//! group counts as lost while the picture runs at 8 fps.

use janjinha_core::delivery::{FrameDelivery, broadcast_loss};

const FPS: u64 = 60;

fn pts(frame: u64) -> u64 {
    frame * 1000 / FPS
}

/// Replays `seconds` of a 60 fps stream with one-second GOPs. The viewer
/// receives a frame when `received(frame)` says so, and reports once per
/// second the newest frame it got and how many frames it got in total. When
/// second `s` ends, the last `in_flight(s)` frames sent have not arrived yet.
fn stream(
    seconds: u64,
    received: impl Fn(u64) -> bool,
    in_flight: impl Fn(u64) -> u64,
) -> Vec<Option<f64>> {
    let mut delivery = FrameDelivery::default();
    let mut reports = Vec::new();
    for second in 0..seconds {
        let sent = (second + 1) * FPS;
        for frame in second * FPS..sent {
            delivery.offered(pts(frame));
        }
        let arrived = (0..sent.saturating_sub(in_flight(second))).filter(|&f| received(f));
        let (got, newest) = arrived.fold((0, 0), |(got, _), frame| (got + 1, pts(frame)));
        reports.push(delivery.report(newest, got));
    }
    reports
}

#[test]
fn a_viewer_that_only_gets_the_start_of_each_gop_loses_most_frames() {
    let reports = stream(5, |frame| frame % FPS < 8, |_| 0);

    let loss = reports.last().copied().flatten().expect("loss measured");
    assert!(loss > 0.8, "8 of 60 frames per second arrive, got loss {loss}");
}

#[test]
fn frames_still_in_flight_are_not_counted_as_lost() {
    // Queueing delay swings between 50 ms and 400 ms from report to report.
    let reports = stream(6, |_| true, |second| if second % 2 == 1 { 24 } else { 3 });

    for loss in reports.into_iter().skip(1) {
        assert_eq!(loss, Some(0.0));
    }
}

#[test]
fn the_first_report_only_sets_the_baseline() {
    // Frames sent before the viewer's first keyframe never reach it.
    let reports = stream(2, |frame| frame >= 30, |_| 0);

    assert_eq!(reports, vec![None, Some(0.0)]);
}

#[test]
fn the_viewer_losing_the_most_frames_sets_the_loss_of_the_broadcast() {
    // One encoder serves everyone: if the relayed viewer loses 85% of the
    // frames, the bitrate must come down even though the other viewer is fine.
    assert_eq!(broadcast_loss([0.0, 0.85]), Some(0.85));
    assert_eq!(broadcast_loss([0.02, 0.0, 0.01]), Some(0.02));
    assert_eq!(broadcast_loss([]), None);
}
