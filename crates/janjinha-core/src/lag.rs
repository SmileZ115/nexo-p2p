//! Per-viewer lag cap: how far one viewer's video may queue up.
//!
//! One encoder serves every viewer, and a viewer whose path is slower than
//! the bitrate queues the difference somewhere. On a direct path QUIC sees
//! loss and keeps the queue in the sender; on the iroh relay the packets ride
//! a TCP tunnel that hides loss, so nothing slows the sender down and the
//! queue grows in the relay until the viewer trails by 10-20 s. Once bytes
//! sit in that tunnel, QUIC priorities no longer put audio ahead of video.
//!
//! The sender knows when it wrote each frame, and the viewer reports once a
//! second the newest frame it received. The frame a report confirms gives a
//! delay sample, `now - written`, which is never below the path's round
//! trip; the lowest sample of the last 30 s (or the connection's RTT, if
//! lower) is the baseline. The oldest frame written and not yet confirmed
//! has been waiting `now - written`: what exceeds the baseline is queue, the
//! lag this module bounds. Unlike the gap between the newest frame sent and
//! the newest received, it does not grow while frames are withheld, since
//! nothing is waiting then, so it also says when the queue has drained.
//!
//! Reports come once a second, and a broadcast several times wider than the
//! path fills seconds of queue in that second, so reacting to each report
//! alone cannot hold the lag near the cap. Once the excess passes [`CAP`]
//! the viewer gets an allowance, a rate its video may not exceed. It starts
//! at 3/4 of the rate the viewer was receiving at, loses another quarter
//! when a frame sent under it still finds a queue, grows when a frame sent
//! under it got through without queue while it held frames back or stays
//! under what the broadcast offers (by a quarter, by half from the second
//! clean report in a row, as when a viewer moves from the relay to a direct
//! path), and is lifted once such a frame got through cleanly under an
//! allowance that covers everything the broadcast offers. One change at a
//! time: the next waits for evidence about frames sent after the last one.
//!
//! Under an allowance a GOP starts only when the queue is under the cap and
//! the previous keyframe is paid for; deltas go out while the allowance
//! lasts, and the first one withheld, or a report over the cap, ends the GOP
//! for that viewer. Keyframes are never split: the decision is per frame.
//! A viewer that has received everything sent to it gets a keyframe at least
//! every [`KEYFRAME_EVERY`] whatever the allowance says, so a path narrower
//! than one keyframe per GOP still shows a picture every few seconds, one
//! keyframe at a time.
//!
//! Frames withheld here never reach the viewer, so `FrameDelivery` counts
//! them as lost and the bitrate controller keeps hearing about the narrow
//! viewer.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// Queue (lag beyond the path's own delay) that engages the cap. Above the
/// 170-330 ms a 125 KB keyframe queues on the 3-6 Mb/s paths a 1080p60
/// broadcast fits, so a keyframe alone does not engage it, and short enough
/// that a capped viewer trails by its round trip plus about half a second.
pub const CAP: Duration = Duration::from_millis(500);
/// A report whose queue stays under this is clean: the allowance may grow.
const CLEAN: Duration = Duration::from_millis(250);
/// How long the lowest delay counts as the path's baseline. Under the cap
/// the queue drains every few seconds, so a fresh low comes long before.
const BASELINE_WINDOW: Duration = Duration::from_secs(30);
/// Span over which the rate a viewer receives at, and the rate the broadcast
/// offers, are measured.
const RATE_WINDOW: Duration = Duration::from_secs(4);
/// Longest a capped viewer that has received everything waits for a keyframe.
pub const KEYFRAME_EVERY: Duration = Duration::from_secs(2);
/// Allowance a viewer can save up: one GOP, so a GOP's keyframe and the
/// deltas the allowance pays for go out together.
const BURST: Duration = Duration::from_secs(1);
/// Share of the allowance kept after a cut.
const CUT: f64 = 0.75;
/// Growth of the allowance after a report under the cap.
const PROBE: f64 = 0.25;
/// Growth from the second clean report in a row on: a path that got much
/// wider (relay to direct) is found in seconds.
const FAST_PROBE: f64 = 0.5;
/// Lowest allowance: 128 kb/s.
const FLOOR_BYTES_PER_S: f64 = 16_000.0;
/// A frame unconfirmed for this long is taken as lost: it no longer holds
/// the queue open (a viewer whose reports stopped must not freeze the cap).
const GIVE_UP: Duration = Duration::from_secs(60);
/// Frames tracked at most (20 s at 60 fps), for a viewer that stops reporting.
const MAX_IN_FLIGHT: usize = 1_200;

/// A video frame offered to one viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    /// MoQ group: one per GOP, starting with its keyframe.
    pub group: u64,
    pub pts_ms: u64,
    pub keyframe: bool,
    pub bytes: usize,
}

/// A change worth one log line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LagChange {
    /// The viewer's queue passed the cap: its video is now limited.
    Engaged {
        /// Queue beyond the path's own delay when the cap engaged.
        excess: Duration,
        /// Rate the viewer's video may use from now on.
        allowance_kbps: u32,
    },
    /// The viewer keeps up with the whole broadcast again.
    Released,
}

#[derive(Clone, Copy, Debug)]
struct Sent {
    group: u64,
    pts_ms: u64,
    at: Instant,
    bytes: usize,
}

#[derive(Clone, Debug)]
struct Allowance {
    bytes_per_s: f64,
    /// Bytes the viewer may still be sent; negative after a keyframe.
    tokens: f64,
    refilled_at: Instant,
    /// When the allowance last changed: frames sent before then say nothing
    /// about the current one.
    changed_at: Instant,
    /// Clean reports in a row that raised the allowance.
    clean_streak: u32,
    /// Whether the allowance held a frame back since it last changed.
    held_back: bool,
}

impl Allowance {
    fn new(now: Instant, bytes_per_s: f64) -> Self {
        Self {
            bytes_per_s: bytes_per_s.max(FLOOR_BYTES_PER_S),
            tokens: 0.0,
            refilled_at: now,
            changed_at: now,
            clean_streak: 0,
            held_back: false,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.refilled_at)
            .as_secs_f64();
        self.refilled_at = now;
        let most = self.bytes_per_s * BURST.as_secs_f64();
        self.tokens = (self.tokens + self.bytes_per_s * elapsed).min(most);
    }

    fn cut(&mut self, now: Instant) {
        self.bytes_per_s = (self.bytes_per_s * CUT).max(FLOOR_BYTES_PER_S);
        self.changed_at = now;
        self.clean_streak = 0;
        self.held_back = false;
    }

    /// A frame sent under the allowance got through, with a queue under the
    /// cap, while the viewer was being sent `sent_bytes_per_s`. Only a
    /// clean path (`clean`) speeds the growth up.
    fn raise(&mut self, now: Instant, sent_bytes_per_s: f64, clean: bool) {
        self.clean_streak = if clean { self.clean_streak + 1 } else { 0 };
        let growth = if self.clean_streak >= 2 {
            FAST_PROBE
        } else {
            PROBE
        };
        // The path just carried what was sent, keyframes the allowance did
        // not pay for included.
        self.bytes_per_s = self.bytes_per_s.max(sent_bytes_per_s) * (1.0 + growth);
        self.changed_at = now;
        self.held_back = false;
    }
}

/// Decides which video frames one viewer is sent, from its reports.
#[derive(Clone, Debug, Default)]
pub struct LagCap {
    /// Frames sent and not yet confirmed, oldest first.
    in_flight: VecDeque<Sent>,
    /// Bytes of every frame the viewer confirmed.
    delivered: u64,
    /// `delivered` at recent reports, oldest first.
    deliveries: VecDeque<(Instant, u64)>,
    /// Sliding-window minimum of the delay samples: increasing delays, each
    /// with when it was seen.
    lows: VecDeque<(Instant, Duration)>,
    /// Queue beyond the baseline at the last report.
    excess: Duration,
    /// When the newest confirmed frame was sent.
    confirmed_sent_at: Option<Instant>,
    /// Set while the viewer is capped.
    allowance: Option<Allowance>,
    /// The group whose frames are going out to this viewer, if any.
    open_group: Option<u64>,
    /// When the last keyframe sent to this viewer was sent.
    last_keyframe_at: Option<Instant>,
    /// Frames offered to this viewer recently: when, their size, and
    /// whether they were sent.
    offered: VecDeque<(Instant, usize, bool)>,
}

impl LagCap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the viewer's video is currently limited.
    pub fn is_capped(&self) -> bool {
        self.allowance.is_some()
    }

    /// Queue beyond the path's own delay at the last report.
    pub fn excess(&self) -> Duration {
        self.excess
    }

    /// Rate the viewer's video may use while capped.
    pub fn allowance_kbps(&self) -> Option<u32> {
        self.allowance
            .as_ref()
            .map(|allowance| kbps(allowance.bytes_per_s))
    }

    /// Whether to write `frame` to this viewer now. A frame admitted counts
    /// as sent at `now`; if writing it fails, call [`LagCap::abandon`].
    pub fn admit(&mut self, now: Instant, frame: VideoFrame) -> bool {
        while self
            .offered
            .front()
            .is_some_and(|(at, ..)| now.saturating_duration_since(*at) > RATE_WINDOW)
        {
            self.offered.pop_front();
        }
        self.offered.push_back((now, frame.bytes, false));

        let send = if frame.keyframe {
            let starts = self.starts_group(now);
            self.open_group = starts.then_some(frame.group);
            starts
        } else if self.open_group != Some(frame.group) {
            false
        } else if let Some(allowance) = &mut self.allowance {
            allowance.refill(now);
            let paid = allowance.tokens >= 0.0;
            if !paid {
                // A GOP's deltas only decode in order: end it here.
                allowance.held_back = true;
                self.open_group = None;
            }
            paid
        } else {
            true
        };
        if !send {
            return false;
        }

        if let Some(allowance) = &mut self.allowance {
            allowance.tokens -= frame.bytes as f64;
        }
        if let Some(offered) = self.offered.back_mut() {
            offered.2 = true;
        }
        if frame.keyframe {
            self.last_keyframe_at = Some(now);
        }
        self.in_flight.push_back(Sent {
            group: frame.group,
            pts_ms: frame.pts_ms,
            at: now,
            bytes: frame.bytes,
        });
        if self.in_flight.len() > MAX_IN_FLIGHT {
            self.in_flight.pop_front();
        }
        true
    }

    /// Whether a GOP starting now goes out to this viewer.
    fn starts_group(&mut self, now: Instant) -> bool {
        let Some(allowance) = &mut self.allowance else {
            return true;
        };
        allowance.refill(now);
        let paid = allowance.tokens >= 0.0;
        if self.excess <= CAP && paid {
            return true;
        }
        if !paid {
            allowance.held_back = true;
        }
        // Bound the wait for a picture, but never queue a keyframe behind
        // frames the viewer has not received yet.
        self.in_flight.is_empty()
            && self
                .last_keyframe_at
                .is_none_or(|at| now.saturating_duration_since(at) >= KEYFRAME_EVERY)
    }

    /// The sender gave up on `group` for this viewer (its stream was reset):
    /// frames of it still in flight will not be confirmed.
    pub fn abandon(&mut self, group: u64) {
        self.in_flight.retain(|sent| sent.group != group);
        if self.open_group == Some(group) {
            self.open_group = None;
        }
    }

    /// A report from the viewer: the presentation time of the newest video
    /// frame it received, if any yet, and the connection's current RTT.
    pub fn report(
        &mut self,
        now: Instant,
        newest_pts_ms: Option<u64>,
        rtt: Option<Duration>,
    ) -> Option<LagChange> {
        let delay = newest_pts_ms.and_then(|newest| self.confirm(now, newest));
        for sample in [delay, rtt].into_iter().flatten() {
            self.observe_delay(now, sample);
        }
        self.in_flight
            .retain(|sent| now.saturating_duration_since(sent.at) < GIVE_UP);
        self.deliveries.push_back((now, self.delivered));
        while self.deliveries.len() > 2
            && self
                .deliveries
                .get(1)
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= RATE_WINDOW)
        {
            self.deliveries.pop_front();
        }

        let oldest_waiting = self.in_flight.front().map(|sent| sent.at);
        let waiting = oldest_waiting.map_or(Duration::ZERO, |at| now.saturating_duration_since(at));
        self.excess = self.lows.front().map_or(Duration::ZERO, |&(_, baseline)| {
            waiting.saturating_sub(baseline)
        });

        let received = self.received_rate(now);
        let (offered, sent) = self.offered_rate();
        if self.excess > CAP {
            self.open_group = None;
            let Some(allowance) = &mut self.allowance else {
                let allowance = Allowance::new(now, received.unwrap_or(0.0) * CUT);
                let allowance_kbps = kbps(allowance.bytes_per_s);
                self.allowance = Some(allowance);
                return Some(LagChange::Engaged {
                    excess: self.excess,
                    allowance_kbps,
                });
            };
            // The frame still waiting was sent under the current allowance.
            if oldest_waiting.is_some_and(|at| at > allowance.changed_at) {
                allowance.cut(now);
            }
            return None;
        }
        let Some(allowance) = &mut self.allowance else {
            return None;
        };
        if oldest_waiting.is_none() {
            // Nothing queued: what was sent beyond the allowance has drained.
            allowance.tokens = allowance.tokens.max(0.0);
        }
        // Only a frame sent under the current allowance says how it fits.
        let tested = self
            .confirmed_sent_at
            .is_some_and(|at| at > allowance.changed_at);
        let clean = self.excess <= CLEAN;
        if !tested {
            return None;
        }
        if clean && allowance.bytes_per_s >= offered {
            // Frames got through promptly under an allowance that carries
            // the whole broadcast (what it held back was burst debt).
            self.allowance = None;
            return Some(LagChange::Released);
        }
        // A GOP that fit in the burst held nothing back, but an allowance
        // under what the broadcast offers holds a later one back.
        if allowance.held_back || allowance.bytes_per_s < offered {
            allowance.raise(now, sent, clean);
        }
        None
    }

    /// Drops the frames up to `newest` from the in-flight list and returns
    /// the delay sample of `newest` itself, if this viewer was sent it.
    fn confirm(&mut self, now: Instant, newest: u64) -> Option<Duration> {
        let mut delay = None;
        while self
            .in_flight
            .front()
            .is_some_and(|sent| sent.pts_ms <= newest)
        {
            let sent = self.in_flight.pop_front()?;
            self.delivered += sent.bytes as u64;
            self.confirmed_sent_at = Some(sent.at);
            if sent.pts_ms == newest {
                delay = Some(now.saturating_duration_since(sent.at));
            }
        }
        delay
    }

    fn observe_delay(&mut self, now: Instant, delay: Duration) {
        while self.lows.back().is_some_and(|&(_, low)| low >= delay) {
            self.lows.pop_back();
        }
        self.lows.push_back((now, delay));
        while self.lows.len() > 1
            && self
                .lows
                .front()
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) > BASELINE_WINDOW)
        {
            self.lows.pop_front();
        }
    }

    /// Bytes per second the viewer confirmed over the last few reports.
    fn received_rate(&self, now: Instant) -> Option<f64> {
        let &(since, delivered) = self.deliveries.front()?;
        let span = now.saturating_duration_since(since).as_secs_f64();
        (span >= 1.0).then(|| (self.delivered - delivered) as f64 / span)
    }

    /// Bytes per second the broadcast offered this viewer recently, and
    /// how many of them it was sent.
    fn offered_rate(&self) -> (f64, f64) {
        let (offered, sent) =
            self.offered
                .iter()
                .fold((0, 0), |(offered, sent), &(_, bytes, was_sent)| {
                    (offered + bytes, if was_sent { sent + bytes } else { sent })
                });
        let window = RATE_WINDOW.as_secs_f64();
        (offered as f64 / window, sent as f64 / window)
    }
}

fn kbps(bytes_per_s: f64) -> u32 {
    (bytes_per_s * 8.0 / 1000.0).round() as u32
}
