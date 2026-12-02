//! Share of video frames a viewer actually receives.
//!
//! A viewer on a path too slow for the bitrate still gets the keyframe and the
//! first deltas of every GOP: the tail is cut when the next GOP starts. No
//! whole group is lost, so group-level loss stays at 0% while the viewer sees
//! 8 fps. Comparing the frames sent with the frames received catches it.
//!
//! The viewer reports the presentation time of the newest frame it received,
//! so only frames sent up to that instant are compared and frames still in
//! flight never count as lost.

use std::collections::VecDeque;

/// Frames sent to one viewer whose delivery is not yet confirmed. A viewer
/// that never reports (an older version) must not grow this without bound.
const MAX_PENDING: usize = 1_200;

/// Tracks the frames sent to one viewer against the frames it reports.
#[derive(Clone, Debug, Default)]
pub struct FrameDelivery {
    /// Frames sent and not yet covered by a report: (pts, sent so far).
    pending: VecDeque<(u64, u64)>,
    sent: u64,
    /// Frames sent up to the newest frame the viewer has reported.
    sent_until_reported: u64,
    /// Totals at the previous report: (sent up to its newest frame, received).
    previous: Option<(u64, u64)>,
}

impl FrameDelivery {
    /// A video frame with presentation time `pts_ms` was handed to this
    /// viewer's sender (whether or not it then made it onto the wire).
    pub fn offered(&mut self, pts_ms: u64) {
        self.sent += 1;
        self.pending.push_back((pts_ms, self.sent));
        if self.pending.len() > MAX_PENDING
            && let Some((_, sent)) = self.pending.pop_front()
        {
            self.sent_until_reported = sent;
        }
    }

    /// The viewer reports that the newest frame it received had presentation
    /// time `newest_pts_ms` and that it received `received` frames in total.
    /// Returns the fraction of the frames sent since the previous report, up
    /// to that newest frame, that never arrived; `None` for the first report,
    /// which only sets the baseline.
    pub fn report(&mut self, newest_pts_ms: u64, received: u64) -> Option<f64> {
        while let Some(&(pts, sent)) = self.pending.front() {
            if pts > newest_pts_ms {
                break;
            }
            self.sent_until_reported = sent;
            self.pending.pop_front();
        }
        let current = (self.sent_until_reported, received);
        let previous = self.previous.replace(current)?;
        let sent = current.0.saturating_sub(previous.0);
        if sent == 0 {
            return None;
        }
        let arrived = current.1.saturating_sub(previous.1);
        Some((sent.saturating_sub(arrived) as f64 / sent as f64).clamp(0.0, 1.0))
    }
}

/// Loss that drives the bitrate of a broadcast: its worst viewer's. One
/// encoder serves every viewer, so a bitrate that one path cannot carry
/// leaves that viewer at a few fps however well the others do.
pub fn broadcast_loss(viewer_losses: impl IntoIterator<Item = f64>) -> Option<f64> {
    viewer_losses.into_iter().reduce(f64::max)
}
