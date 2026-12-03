//! A viewer on a path slower than the broadcast must not trail it by
//! seconds. The relay carries QUIC inside a TCP tunnel that hides loss, so
//! nothing slows the sender down: without a cap the viewer's queue, and with
//! it the viewer's lag, grows for as long as the broadcast lasts.
//!
//! These tests replay a 60 fps stream with 1 s GOPs over a simulated path,
//! one millisecond at a time: a bottleneck with an unbounded FIFO queue (the
//! relay's tunnel), a fixed propagation delay each way, and a viewer that
//! reports the newest frame it received once a second, as `moq.rs` does.
//! Each scenario runs with the reports landing at several points of the GOP.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use janjinha_core::delivery::FrameDelivery;
use janjinha_core::lag::{LagCap, LagChange, VideoFrame};

const FPS: u64 = 60;

/// When, within each second, the viewer's report reaches the sender.
const REPORT_PHASES_MS: [u64; 4] = [0, 250, 500, 750];

/// Presentation time of frame `index`, which is also when it is captured.
fn pts(index: u64) -> u64 {
    index * 1000 / FPS
}

/// Frame sizes of a stream with one keyframe per second.
#[derive(Clone, Copy)]
struct Stream {
    keyframe: usize,
    delta: usize,
}

/// 1080p60 at about 6.9 Mb/s: 125 KB keyframes and 12.5 KB deltas.
const HEAVY: Stream = Stream {
    keyframe: 125_000,
    delta: 12_500,
};

/// The same keyframes with smaller deltas: about 5.3 Mb/s.
const FITS_6_MBPS: Stream = Stream {
    keyframe: 125_000,
    delta: 9_000,
};

/// A still desktop: big keyframes, almost empty deltas.
const STILL_SCREEN: Stream = Stream {
    keyframe: 125_000,
    delta: 500,
};

/// A path: bottleneck rate over time and propagation delay each way.
struct Path {
    kbps: Box<dyn Fn(u64) -> u64>,
    one_way_ms: u64,
}

impl Path {
    fn steady(kbps: u64, rtt_ms: u64) -> Self {
        Self {
            kbps: Box::new(move |_| kbps),
            one_way_ms: rtt_ms / 2,
        }
    }

    /// `before` kb/s until `at_s`, then `after` kb/s.
    fn changing(before: u64, at_s: u64, after: u64, rtt_ms: u64) -> Self {
        Self {
            kbps: Box::new(move |t_ms| if t_ms < at_s * 1000 { before } else { after }),
            one_way_ms: rtt_ms / 2,
        }
    }
}

struct Arrival {
    at_ms: u64,
    pts: u64,
    keyframe: bool,
}

/// What happened during a replay.
struct Run {
    seconds: u64,
    arrivals: Vec<Arrival>,
    changes: Vec<(u64, LagChange)>,
    /// When each frame the cap withheld was captured.
    withheld: Vec<u64>,
    /// Frame loss the sender measured at each report, as `PeerTelemetry` does.
    frame_loss: Vec<(u64, f64)>,
}

impl Run {
    /// The longest a frame arriving at or after `from_s` took from capture
    /// to the viewer, in milliseconds.
    fn worst_lag_from(&self, from_s: u64) -> u64 {
        self.arrivals
            .iter()
            .filter(|a| a.at_ms >= from_s * 1000)
            .map(|a| a.at_ms - a.pts)
            .max()
            .unwrap_or(0)
    }

    /// Lag of the last frame that arrived, in milliseconds.
    fn final_lag(&self) -> u64 {
        self.arrivals.last().map_or(0, |a| a.at_ms - a.pts)
    }

    /// Frames per second the viewer received from `from_s` to the end.
    fn fps_from(&self, from_s: u64) -> f64 {
        let frames = self
            .arrivals
            .iter()
            .filter(|a| a.at_ms >= from_s * 1000)
            .count();
        frames as f64 / (self.seconds - from_s) as f64
    }

    /// The longest the viewer waited for a keyframe from `from_s` to the
    /// end, in milliseconds.
    fn longest_keyframe_wait_from(&self, from_s: u64) -> u64 {
        let mut previous = from_s * 1000;
        let mut longest = 0;
        for arrival in self
            .arrivals
            .iter()
            .filter(|a| a.keyframe && a.at_ms >= from_s * 1000)
        {
            longest = longest.max(arrival.at_ms - previous);
            previous = arrival.at_ms;
        }
        longest.max((self.seconds * 1000).saturating_sub(previous))
    }

    fn engaged(&self) -> Vec<u64> {
        self.changes
            .iter()
            .filter(|(_, change)| matches!(change, LagChange::Engaged { .. }))
            .map(|(t, _)| *t)
            .collect()
    }

    fn released(&self) -> Vec<u64> {
        self.changes
            .iter()
            .filter(|(_, change)| *change == LagChange::Released)
            .map(|(t, _)| *t)
            .collect()
    }
}

/// Replays `seconds` of `stream` to one viewer over `path`, through a lag
/// cap when `capped`. The viewer reports when it subscribes, just before the
/// first frame, and then once a second; its reports reach the sender
/// `phase_ms` into each second.
fn replay(phase_ms: u64, seconds: u64, stream: Stream, path: &Path, capped: bool) -> Run {
    let t0 = Instant::now();
    let mut cap = LagCap::new();
    let mut delivery = FrameDelivery::default();
    let mut run = Run {
        seconds,
        arrivals: Vec::new(),
        changes: Vec::new(),
        withheld: Vec::new(),
        frame_loss: Vec::new(),
    };
    // Frames in the bottleneck's queue: (pts, bytes left, keyframe, queued at).
    let mut queue: VecDeque<(u64, usize, bool, u64)> = VecDeque::new();
    let mut credit = 0.0f64;
    // Frames past the bottleneck: (arrival time, pts, keyframe).
    let mut propagating: VecDeque<(u64, u64, bool)> = VecDeque::new();
    // Reports on their way back: (arrival time, newest pts, frames received).
    let mut reports: VecDeque<(u64, Option<u64>, u64)> = VecDeque::from([(0, None, 0)]);
    let mut newest = None;
    let mut received = 0u64;
    let mut next_frame = 0u64;

    for t in 0..seconds * 1000 {
        let now = t0 + Duration::from_millis(t);

        while reports.front().is_some_and(|r| r.0 <= t) {
            let (_, newest_pts, got) = reports.pop_front().unwrap();
            // QUIC's own RTT estimate: what the bytes leaving the queue now
            // waited, as on a relay whose tunnel hides the queue.
            let waited = queue.front().map_or(0, |front| t - front.3);
            let rtt = Duration::from_millis(2 * path.one_way_ms + waited);
            if let Some(change) = cap.report(now, newest_pts, Some(rtt)) {
                run.changes.push((t, change));
            }
            if let Some(loss) = newest_pts.and_then(|p| delivery.report(p, got)) {
                run.frame_loss.push((t, loss));
            }
        }

        while pts(next_frame) <= t {
            let keyframe = next_frame.is_multiple_of(FPS);
            let frame = VideoFrame {
                group: next_frame / FPS + 1,
                pts_ms: pts(next_frame),
                keyframe,
                bytes: if keyframe {
                    stream.keyframe
                } else {
                    stream.delta
                },
            };
            delivery.offered(frame.pts_ms);
            if !capped || cap.admit(now, frame) {
                queue.push_back((frame.pts_ms, frame.bytes, keyframe, t));
            } else {
                run.withheld.push(frame.pts_ms);
            }
            next_frame += 1;
        }

        if queue.is_empty() {
            credit = 0.0;
        } else {
            credit += (path.kbps)(t) as f64 / 8.0;
        }
        while let Some(front) = queue.front_mut() {
            let sent = front.1.min(credit as usize);
            credit -= sent as f64;
            front.1 -= sent;
            if front.1 > 0 {
                break;
            }
            let (pts, _, keyframe, _) = queue.pop_front().unwrap();
            propagating.push_back((t + path.one_way_ms, pts, keyframe));
        }

        while propagating.front().is_some_and(|p| p.0 <= t) {
            let (at_ms, pts, keyframe) = propagating.pop_front().unwrap();
            received += 1;
            newest = Some(pts);
            run.arrivals.push(Arrival {
                at_ms,
                pts,
                keyframe,
            });
        }

        if (t + path.one_way_ms) % 1000 == phase_ms {
            reports.push_back((t + path.one_way_ms, newest, received));
        }
    }
    run
}

#[test]
fn without_a_cap_a_viewer_on_a_500_kbps_relay_falls_further_behind_every_second() {
    let path = Path::steady(500, 200);

    let half = replay(250, 30, HEAVY, &path, false).final_lag();
    let full = replay(250, 60, HEAVY, &path, false).final_lag();

    assert!(half > 20_000, "after 30 s the viewer trails by {half} ms");
    assert!(full > half + 20_000, "after 60 s it trails by {full} ms");
}

#[test]
fn a_capped_viewer_on_a_500_kbps_relay_stays_within_seconds_of_the_broadcast() {
    for phase in REPORT_PHASES_MS {
        let run = replay(phase, 120, HEAVY, &Path::steady(500, 200), true);

        // Once the backlog of the first second has drained, every frame
        // reaches the viewer within 2.5 s of capture: a 125 KB keyframe
        // alone takes 2 s at 500 kb/s.
        let settled = run.worst_lag_from(30);
        assert!(
            settled <= 2_500,
            "phase {phase}: a frame arrived {settled} ms after capture"
        );
        // The first second goes out whole, before any report can show the
        // queue (1.5 s of a 6.9 Mb/s broadcast take 21 s at 500 kb/s); even
        // that backlog drains and never builds up again.
        let worst = run.worst_lag_from(0);
        assert!(
            worst <= 25_000,
            "phase {phase}: a frame arrived {worst} ms after capture"
        );
        // The viewer still gets a fresh picture every few seconds.
        let wait = run.longest_keyframe_wait_from(30);
        assert!(wait <= 4_500, "phase {phase}: {wait} ms without a keyframe");
        assert_eq!(
            run.engaged().len(),
            1,
            "phase {phase}: engaged at {:?} ms",
            run.engaged()
        );
    }
}

#[test]
fn a_capped_viewer_on_a_3_mbps_path_gets_the_start_of_every_gop_promptly() {
    for phase in REPORT_PHASES_MS {
        let run = replay(phase, 120, HEAVY, &Path::steady(3_000, 200), true);

        // The allowance lets through as many deltas as the path carries,
        // not only keyframes.
        let fps = run.fps_from(30);
        assert!(fps >= 8.0, "phase {phase}: {fps:.1} fps");
        let lag = run.worst_lag_from(30);
        assert!(
            lag <= 2_500,
            "phase {phase}: a frame arrived {lag} ms after capture"
        );
    }
}

#[test]
fn frames_the_cap_withholds_still_count_as_lost() {
    // The bitrate controller must keep seeing the narrow viewer (the worst
    // viewer drives the shared encoder).
    for phase in REPORT_PHASES_MS {
        let run = replay(phase, 60, HEAVY, &Path::steady(500, 200), true);

        assert!(!run.withheld.is_empty());
        let late: Vec<f64> = run
            .frame_loss
            .iter()
            .filter(|(t, _)| *t >= 30_000)
            .map(|(_, loss)| *loss)
            .collect();
        assert!(!late.is_empty());
        assert!(
            late.iter().all(|&loss| loss > 0.5),
            "phase {phase}: frame loss {late:?}"
        );
    }
}

#[test]
fn a_6_mbps_path_with_a_steady_300_ms_rtt_is_never_capped() {
    for phase in REPORT_PHASES_MS {
        let run = replay(phase, 180, FITS_6_MBPS, &Path::steady(6_000, 300), true);

        assert_eq!(run.changes, vec![], "phase {phase}");
        assert_eq!(run.withheld, Vec::<u64>::new(), "phase {phase}");
    }
}

#[test]
fn the_keyframes_of_a_still_screen_alone_do_not_engage_the_cap() {
    // Each 125 KB keyframe queues for half a second on a 2 Mb/s path, but
    // the broadcast fits it on average.
    for phase in REPORT_PHASES_MS {
        let run = replay(phase, 120, STILL_SCREEN, &Path::steady(2_000, 200), true);

        assert_eq!(run.changes, vec![], "phase {phase}");
        assert_eq!(run.withheld, Vec::<u64>::new(), "phase {phase}");
    }
}

#[test]
fn the_cap_releases_once_the_path_recovers() {
    for phase in REPORT_PHASES_MS {
        // The viewer moves from the relay to a direct path after 30 s.
        let run = replay(
            phase,
            90,
            HEAVY,
            &Path::changing(500, 30, 20_000, 200),
            true,
        );

        let released = run.released();
        assert_eq!(
            released.len(),
            1,
            "phase {phase}: released at {released:?} ms"
        );
        // From 500 kb/s to the 6.9 Mb/s broadcast takes some six raises.
        let after = released[0] - 30_000;
        assert!(
            after <= 12_000,
            "phase {phase}: released {after} ms after the path recovered"
        );
        // From the next GOP on every frame goes out and arrives promptly.
        assert!(
            run.withheld.iter().all(|&pts| pts < released[0] + 1_000),
            "phase {phase}: frames withheld after the release"
        );
        let lag = run.worst_lag_from(released[0] / 1000 + 5);
        assert!(
            lag <= 400,
            "phase {phase}: a frame arrived {lag} ms after capture"
        );
    }
}
