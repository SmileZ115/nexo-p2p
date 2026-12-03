//! Simulcast: which track each viewer of a broadcast receives.
//!
//! One encoder serving every viewer has to follow its worst one (invariant
//! 15), so a single friend on a slow relay path drags four friends on direct
//! paths down to 270p. A simulcast broadcast encodes two renditions as
//! separate tracks: the top track (the adaptive quality ladder) and, only
//! while some viewer needs it, a low track that stays at 60 fps. The
//! allocator gives each viewer the highest track its path carries, and each
//! track's bitrate controller listens only to its own viewers, so the
//! worst-viewer rule holds per track.
//!
//! The allocator only decides. The sender calls [`Allocator::report`] on
//! every telemetry message and [`Allocator::leave`] when a viewer goes;
//! whenever [`Allocator::track`] of a viewer changes (after a report or
//! after the low track starts or stops), it asks that track's keyframe
//! pacer for a keyframe and moves the viewer at it ([`TrackSwitch`]). Each
//! encoder's monitor takes its loss from [`Allocator::track_loss`], and the
//! sender starts or stops the low encoder when [`Allocator::low_encoder`]
//! says so and [`LowGate`] lets it: never beside a struggling top encoder.

use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

use crate::delivery::broadcast_loss;
use crate::preset::Preset;
use crate::quality::{Adaptive, Quality, smaller_profile};
use crate::route::Route;

/// A viewer losing up to this share of the top track's frames still carries
/// three quarters of it, so a cut of the top's bitrate (to 76% or 62%) fixes
/// its loss: it stays on top and the top's controller makes room for it,
/// as `keeps_rung` keeps a rung down to 3/4 of its bitrate. A viewer losing
/// more is an outlier the others should not pay for.
const MAX_SHARED_LOSS: f64 = 0.25;

/// A viewer moves up only after this long without losing a frame, the same
/// wait the quality ladder takes before it raises anything.
const HEALTHY_FOR: Duration = Duration::from_secs(10);

/// A viewer moved down a second time (after moving up again) waits this
/// long before the next move up, doubling with each further failure up to
/// 8x (8 min), as the quality ladder's `ProbeBackoff` does. Without it a
/// viewer on a path that never carries the top track would stutter every
/// 12 s.
const UP_RETRY_AFTER: Duration = Duration::from_secs(60);
const UP_RETRY_MAX_DOUBLINGS: u32 = 3;
/// Failed moves up are forgotten after this long without moving down.
const UP_FAILURES_FORGOTTEN_AFTER: Duration = Duration::from_secs(600);

/// A report older than this says nothing about the viewer's path now (the
/// same freshness `Broadcast::monitor` asks of telemetry).
const FRESH_FOR: Duration = Duration::from_secs(9);

/// After a viewer changes track it counts for neither encoder for this long:
/// the sender moves it at the next keyframe of its new track, and its next
/// reports still cover frames of the old one.
const SWITCH_SETTLE: Duration = Duration::from_secs(4);

/// A viewer moved down while the low encoder is not running yet still
/// receives the top track, but the top's controller ignores it for this
/// long: starting an encoder takes a second or two, and cutting everyone's
/// bitrate for that moment is what simulcast avoids. If the low track is
/// still not running by then, the viewer counts for the top track again, as
/// without simulcast.
const LOW_START_GRACE: Duration = Duration::from_secs(5);

/// The low encoder keeps running this long after its last viewer left it
/// ("dynacast"): a viewer whose path wavers gets it back at once instead of
/// waiting for an encoder to start, and a room where everyone is direct
/// pays for one encoder only.
const LOW_LINGER: Duration = Duration::from_secs(120);

/// Highest rung of the low track on the quality ladder: 960×540 at 60 fps,
/// a quarter of 1080p60's pixels (what the second encoder costs at most).
pub const LOW_TOP_RUNG: usize = 2;

/// Highest bitrate of the low track: what promotes the quality ladder from
/// 540p60 into 720p60, so the low track tops out at 540p60.
pub const LOW_MAX_KBPS: u32 = 2_500;

/// Bitrate the low encoder starts at when no viewer's path was measured:
/// what promotes the ladder into 540p60.
const LOW_START_KBPS: u32 = 1_400;

/// How long the top encoder may fall behind its source while the low
/// encoder runs before the low encoder stops: two monitor samples, so one
/// slow second (a scene change, a game loading) does not stop it.
const LOW_MAY_SLOW_TOP_FOR: Duration = Duration::from_secs(4);

/// After the low encoder left the top behind, or failed to start, it is
/// not started again for this long, doubling with each further failure up
/// to 8x (16 min), as the quality ladder waits before retrying a rung the
/// encoder could not sustain.
const LOW_RETRY_AFTER: Duration = Duration::from_secs(120);
const LOW_RETRY_MAX_DOUBLINGS: u32 = 3;
/// A failure is forgotten once this long passed after its wait ended
/// without another.
const LOW_FAILURES_FORGOTTEN_AFTER: Duration = Duration::from_secs(600);

/// One of the two renditions of a simulcast broadcast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Track {
    /// The adaptive track every viewer starts on (up to 1080p60).
    #[default]
    Top,
    /// The 60 fps track for viewers whose path cannot carry the top one
    /// (540p60 at most), encoded only while some viewer needs it.
    Low,
}

/// Which video frames one viewer of a simulcast broadcast is sent: those of
/// one track at a time, moving to another track only at a keyframe of it
/// (its deltas cannot be decoded without one), in groups numbered for this
/// viewer alone.
///
/// The viewer drops any group older than the newest it has seen, takes late
/// frames of the group just before the newest as normal overlap, and counts
/// a gap of two as lost GOPs. Both tracks draw their group ids from one
/// counter, so a track's groups are not consecutive at the source: each
/// viewer gets its own consecutive numbering, rising across moves.
#[derive(Clone, Debug, Default)]
pub struct TrackSwitch {
    current: Track,
    wanted: Track,
    /// The group being sent: its id at the source and for this viewer.
    group: Option<(u64, u64)>,
    /// Last group id given to this viewer.
    numbered: u64,
}

impl TrackSwitch {
    /// Track whose frames the viewer is sent now.
    pub fn current(&self) -> Track {
        self.current
    }

    /// Track the viewer moves to at that track's next keyframe (the current
    /// one when it is not moving).
    pub fn wanted(&self) -> Track {
        self.wanted
    }

    /// The viewer should receive `track`; returns whether that is news.
    pub fn want(&mut self, track: Track) -> bool {
        let changed = self.wanted != track;
        self.wanted = track;
        changed
    }

    /// A video frame of `track`, in group `group` at the source: the group
    /// this viewer receives it in, or `None` when it is not for this viewer
    /// (another track, a delta before the keyframe that moves it, or a late
    /// frame of a group already replaced).
    pub fn admit(&mut self, track: Track, group: u64, keyframe: bool) -> Option<u64> {
        if track != self.current {
            if track != self.wanted || !keyframe {
                return None;
            }
            self.current = track;
            self.group = None;
        }
        match self.group {
            Some((source, numbered)) if source == group => Some(numbered),
            Some((source, _)) if group < source => None,
            _ => {
                self.numbered += 1;
                self.group = Some((group, self.numbered));
                Some(self.numbered)
            }
        }
    }
}

/// What one viewer's telemetry told the sender (once a second).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewerReport {
    /// Path the viewer's connection uses now.
    pub route: Route,
    /// Share of the video frames sent since the previous report that never
    /// arrived (`PeerTelemetry::loss_frac`); `None` until measured.
    pub loss: Option<f64>,
    /// Bitrate the viewer received since the previous report
    /// (`PeerTelemetry::kbps`). On a path that loses frames it is what the
    /// path carries.
    pub delivered_kbps: Option<u32>,
    /// What the sender's transport says the path could carry: the selected
    /// path's congestion window over its smoothed round-trip time. `None`
    /// while the sender does not measure it.
    pub capacity_kbps: Option<u32>,
}

impl Default for ViewerReport {
    fn default() -> Self {
        Self {
            route: Route::Unknown,
            loss: None,
            delivered_kbps: None,
            capacity_kbps: None,
        }
    }
}

/// What the sender should do with the low track's encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowEncoder {
    /// Not running and nobody needs it.
    Off,
    /// A viewer needs the low track: start the encoder, then call
    /// [`Allocator::low_started`] once the track has its first keyframe.
    Start,
    /// Running, and needed (or needed recently).
    Keep,
    /// Running and unneeded for a while: stop it, then call
    /// [`Allocator::low_stopped`].
    Stop,
}

/// How often a viewer was moved down, and when it may move up again.
#[derive(Clone, Copy, Debug)]
struct UpBackoff {
    failures: u32,
    last_failure: Instant,
    retry_at: Instant,
}

impl UpBackoff {
    /// The viewer was moved down at `now`, after `previous`.
    fn after(previous: Option<Self>, now: Instant) -> Self {
        let failures = match previous {
            Some(backoff)
                if now.saturating_duration_since(backoff.last_failure)
                    < UP_FAILURES_FORGOTTEN_AFTER =>
            {
                backoff.failures + 1
            }
            _ => 1,
        };
        let wait = match failures {
            1 => Duration::ZERO,
            _ => UP_RETRY_AFTER * (1 << (failures - 2).min(UP_RETRY_MAX_DOUBLINGS)),
        };
        Self {
            failures,
            last_failure: now,
            retry_at: now + wait,
        }
    }
}

#[derive(Clone, Debug)]
struct Viewer {
    /// Path of the viewer's connection: what was learned about the viewer
    /// holds for this path only.
    route: Route,
    /// Track the allocator wants this viewer on.
    wanted: Track,
    /// Whether the viewer's path carried the top track at its latest
    /// report; `None` without evidence either way.
    keeps_top: Option<bool>,
    reported_at: Instant,
    /// Since when the viewer, below the top track, has lost no frame and
    /// the top track has fitted its estimate.
    healthy_since: Option<Instant>,
    /// What the viewer's path carries, as last measured.
    estimate_kbps: Option<u32>,
    /// When the track the viewer receives last changed.
    moved_at: Option<Instant>,
    /// When the viewer was last moved down.
    demoted_at: Option<Instant>,
    backoff: Option<UpBackoff>,
    /// The viewer can only receive the top track (see [`Allocator::pin_top`]).
    pinned: bool,
}

impl Viewer {
    fn new(now: Instant, route: Route) -> Self {
        Self {
            route,
            wanted: Track::Top,
            keeps_top: None,
            reported_at: now,
            healthy_since: None,
            estimate_kbps: None,
            moved_at: None,
            demoted_at: None,
            backoff: None,
            pinned: false,
        }
    }

    /// The connection moved to another path (relay ↔ direct): what was
    /// learned on the old one says nothing about the new one. The viewer
    /// keeps its track until the new path shows how it does.
    fn route_changed(&mut self, route: Route) {
        self.route = route;
        self.keeps_top = None;
        self.healthy_since = None;
        self.estimate_kbps = None;
        self.backoff = None;
    }

    fn may_move_up(&self, now: Instant) -> bool {
        self.backoff.is_none_or(|backoff| now >= backoff.retry_at)
    }

    fn move_to(&mut self, track: Track, now: Instant, low_running: bool) {
        let before = self.track(low_running);
        self.wanted = track;
        self.healthy_since = None;
        if track == Track::Low {
            self.demoted_at = Some(now);
            self.backoff = Some(UpBackoff::after(self.backoff, now));
        }
        if self.track(low_running) != before {
            self.moved_at = Some(now);
        }
    }

    /// Whether its latest report still describes its path.
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.reported_at) < FRESH_FOR
    }

    /// Track the viewer receives: the low one only once its encoder runs.
    fn track(&self, low_running: bool) -> Track {
        match self.wanted {
            Track::Low if low_running => Track::Low,
            _ => Track::Top,
        }
    }
}

/// Whether a viewer below the top track may move up to it: the top track's
/// bitrate is at most 4/5 of what the viewer's path is estimated to carry
/// (iroh-live's 1.25× rule; encoders overshoot their target in bursts and
/// estimates are noisy). The estimate is the larger of the transport's
/// capacity and what the viewer received. Without a capacity estimate a
/// viewer that lost nothing is given the benefit of the doubt: the move
/// itself is the probe, and a failed one is paid for by that viewer alone.
fn top_fits(report: ViewerReport, top_kbps: u32) -> bool {
    report.capacity_kbps.is_none_or(|capacity| {
        let estimate = capacity.max(report.delivered_kbps.unwrap_or(0));
        u64::from(top_kbps) * 5 <= u64::from(estimate) * 4
    })
}

/// The low track's bitrate controller: the same quality ladder as the top
/// track (60 fps first, only resolution gives way to the network, 30 fps
/// only for an encoder short of frames), capped at 540p60 and
/// `LOW_MAX_KBPS`, starting at `start_kbps` (see
/// [`Allocator::low_start_kbps`]) on the rung that bitrate keeps. Feed it
/// only the low track's viewers (see [`Allocator::track_loss`]) and give
/// its profile the top track's nominal preset: the rung caps it.
pub fn low_controller(upload_kbps: Option<u32>, start_kbps: u32, now: Instant) -> Adaptive {
    Adaptive::new(Quality::Auto { upload_kbps }, LOW_MAX_KBPS, now)
        .with_top_rung(LOW_TOP_RUNG)
        .starting_at(start_kbps)
}

/// How the top track's encoder is doing, as the broadcast's monitor sees it.
#[derive(Clone, Copy)]
pub struct TopEncoder {
    /// The broadcast's full profile: the top track's rung 0.
    pub nominal: Preset,
    /// Rung the top track is encoded at (`Adaptive::step`).
    pub rung: usize,
    /// The top's ladder holds every rung at 30 fps (`Adaptive::fps_capped`).
    pub fps_capped: bool,
    /// Frames per second the source delivered, if measured.
    pub capture_fps: Option<u32>,
    /// Frames per second out of the top encoder; `None` while the source is
    /// idle.
    pub encoded_fps: Option<u32>,
    /// Frame rate of the rung being encoded.
    pub target_fps: u32,
}

impl TopEncoder {
    /// Whether the top track is larger than the low track can ever be: at
    /// 540p60 or below the low track would be the same picture, encoded
    /// twice.
    fn above_low_track(&self) -> bool {
        let pixels = |preset: Preset| u64::from(preset.width) * u64::from(preset.height);
        pixels(smaller_profile(self.nominal, self.rung))
            > pixels(smaller_profile(self.nominal, LOW_TOP_RUNG))
    }

    /// Whether the encoder loses frames the source delivered, with the
    /// quality ladder's tolerance. A source that delivers fewer frames (a
    /// game at 45 fps, a still screen) is not a busy encoder.
    fn behind(&self) -> bool {
        let tolerance = (self.target_fps / 15).max(2);
        let source = self
            .capture_fps
            .map_or(self.target_fps, |fps| fps.min(self.target_fps));
        self.encoded_fps
            .is_some_and(|encoded| encoded + tolerance < source)
    }
}

/// Why the low track's encoder may not run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LowBlocked {
    /// The top track is at 540p60 or below: the low one would be as big.
    TopTooSmall,
    /// The top encoder is held at 30 fps: it has no frames to spare.
    TopCapped,
    /// The top encoder loses frames the source delivers.
    TopBehind,
    /// The low encoder recently left the top behind or failed to start.
    Waiting,
    /// The broadcast changed codec: the running low encoder still makes
    /// the old one. It stops so its viewers move to the top track, and may
    /// start again at once in the new codec.
    CodecChanged,
}

#[derive(Clone, Copy, Debug)]
struct LowFailure {
    failures: u32,
    at: Instant,
    wait: Duration,
}

/// Decides whether the low track's encoder may run beside the top one. A
/// second encoder costs the machine what the top encoder may need: it never
/// starts while the top one is struggling, and one that leaves the top
/// behind stops and waits before the next try. Viewers that want the low
/// track meanwhile stay on the top one and count for its controller.
#[derive(Clone, Debug, Default)]
pub struct LowGate {
    /// Since when the top has been behind while the low encoder runs.
    top_behind_since: Option<Instant>,
    failure: Option<LowFailure>,
    /// The broadcast changed codec since the last check.
    codec_changed: bool,
}

impl LowGate {
    /// The broadcast changed codec: a low encoder running now makes the old
    /// one, and the next check stops it (no failure, no wait).
    pub fn codec_changed(&mut self) {
        self.codec_changed = true;
    }

    /// Whether the low encoder may run at `now`, `running` or not: `None`
    /// if so, else why not (stop it if it runs).
    pub fn check(&mut self, now: Instant, top: TopEncoder, running: bool) -> Option<LowBlocked> {
        if std::mem::take(&mut self.codec_changed) && running {
            self.top_behind_since = None;
            return Some(LowBlocked::CodecChanged);
        }
        if !top.above_low_track() {
            self.top_behind_since = None;
            return Some(LowBlocked::TopTooSmall);
        }
        if top.fps_capped {
            self.top_behind_since = None;
            return Some(LowBlocked::TopCapped);
        }
        if !running {
            self.top_behind_since = None;
            if top.behind() {
                return Some(LowBlocked::TopBehind);
            }
            let waiting = self
                .failure
                .is_some_and(|failure| now < failure.at + failure.wait);
            return waiting.then_some(LowBlocked::Waiting);
        }
        if !top.behind() {
            self.top_behind_since = None;
            return None;
        }
        let since = *self.top_behind_since.get_or_insert(now);
        if now.saturating_duration_since(since) < LOW_MAY_SLOW_TOP_FOR {
            return None;
        }
        self.top_behind_since = None;
        self.failed(now);
        Some(LowBlocked::TopBehind)
    }

    /// The low encoder failed (to start, or by leaving the top behind):
    /// wait before the next try, longer after each recent failure.
    pub fn failed(&mut self, now: Instant) {
        let failures = match self.failure {
            Some(last)
                if now.saturating_duration_since(last.at)
                    < last.wait + LOW_FAILURES_FORGOTTEN_AFTER =>
            {
                last.failures + 1
            }
            _ => 1,
        };
        let doublings = (failures - 1).min(LOW_RETRY_MAX_DOUBLINGS);
        self.failure = Some(LowFailure {
            failures,
            at: now,
            wait: LOW_RETRY_AFTER * (1 << doublings),
        });
    }
}

/// What a viewer's path carries according to one report. A path that loses
/// frames carries what the viewer received (the transport's estimate then
/// overstates it); a path that loses nothing carries at least that, and the
/// transport's estimate if larger.
fn path_estimate(report: ViewerReport) -> Option<u32> {
    let losing = report.loss.is_some_and(|loss| loss > 0.0);
    let capacity = report.capacity_kbps.filter(|_| !losing);
    capacity.into_iter().chain(report.delivered_kbps).max()
}

/// Gives each viewer of one broadcast the track its path carries, and
/// decides when the low track's encoder runs.
pub struct Allocator<K> {
    viewers: HashMap<K, Viewer>,
    low_running: bool,
    /// Since when no viewer has needed the low track.
    low_idle_since: Option<Instant>,
}

impl<K: Eq + Hash + Clone> Default for Allocator<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash + Clone> Allocator<K> {
    pub fn new() -> Self {
        Self {
            viewers: HashMap::new(),
            low_running: false,
            low_idle_since: None,
        }
    }

    /// `viewer` reported at `now` while the top track is encoded at
    /// `top_kbps`. Returns the track it should receive now.
    ///
    /// A viewer on the top track that loses more than a quarter of its
    /// frames moves down at once, unless no other viewer on top carries it
    /// either: then the top track is the wrong size for everyone (or the
    /// sender's upload is full) and its own controller has to lower it. A
    /// smaller loss is left to the top's controller too. A viewer below the
    /// top track moves up after `HEALTHY_FOR` without losing a frame, if the
    /// top track fits its estimate and its earlier moves up did not fail
    /// recently. A change of route forgets all of that.
    pub fn report(
        &mut self,
        now: Instant,
        viewer: K,
        report: ViewerReport,
        top_kbps: u32,
    ) -> Track {
        let others_keep_top = self.viewers.iter().any(|(other, state)| {
            *other != viewer
                && self.counts_for(now, other) == Some(Track::Top)
                && state.fresh(now)
                && state.keeps_top == Some(true)
        });
        let low_running = self.low_running;
        let state = self
            .viewers
            .entry(viewer)
            .or_insert_with(|| Viewer::new(now, report.route));
        if report.route != Route::Unknown && report.route != state.route {
            state.route_changed(report.route);
        }
        state.reported_at = now;
        state.keeps_top = report.loss.map(|loss| loss <= MAX_SHARED_LOSS);
        if let Some(estimate) = path_estimate(report) {
            state.estimate_kbps = Some(estimate);
        }
        match state.wanted {
            Track::Top => {
                if !state.pinned && state.keeps_top == Some(false) && others_keep_top {
                    state.move_to(Track::Low, now, low_running);
                }
            }
            Track::Low => {
                let clean = report.loss.is_some_and(|loss| loss <= 0.0);
                if clean && top_fits(report, top_kbps) {
                    let since = *state.healthy_since.get_or_insert(now);
                    if now.saturating_duration_since(since) >= HEALTHY_FOR && state.may_move_up(now)
                    {
                        state.move_to(Track::Top, now, low_running);
                    }
                } else {
                    state.healthy_since = None;
                }
            }
        }
        let track = state.track(low_running);
        self.note_low_need(now);
        track
    }

    /// `viewer` can only receive the top track (a version without
    /// simulcast). Its reports still count: a clean path shows the top track
    /// fits, so another viewer losing frames on it may move down, and its
    /// own loss reaches the top's controller as it did before simulcast.
    pub fn pin_top(&mut self, now: Instant, viewer: K) {
        let state = self
            .viewers
            .entry(viewer)
            .or_insert_with(|| Viewer::new(now, Route::Unknown));
        state.pinned = true;
        state.wanted = Track::Top;
        self.note_low_need(now);
    }

    /// `viewer` left the broadcast.
    pub fn leave(&mut self, now: Instant, viewer: &K) {
        self.viewers.remove(viewer);
        self.note_low_need(now);
    }

    fn low_needed(&self) -> bool {
        self.viewers
            .values()
            .any(|state| state.wanted == Track::Low)
    }

    /// Starts or ends the low track's idle time.
    fn note_low_need(&mut self, now: Instant) {
        if self.low_needed() {
            self.low_idle_since = None;
        } else {
            self.low_idle_since.get_or_insert(now);
        }
    }

    /// Track `viewer` should receive now.
    pub fn track(&self, viewer: &K) -> Track {
        self.viewers
            .get(viewer)
            .map_or(Track::Top, |state| state.track(self.low_running))
    }

    /// Track the allocator wants `viewer` on, whether or not the low
    /// encoder runs yet.
    pub fn wanted(&self, viewer: &K) -> Track {
        self.viewers
            .get(viewer)
            .map_or(Track::Top, |state| state.wanted)
    }

    /// Track whose encoder listens to `viewer`'s telemetry: `None` while
    /// it is between tracks (see `SWITCH_SETTLE` and `LOW_START_GRACE`).
    /// Split the viewers' RTTs and `Signals::viewers` by it too
    /// (`Signals::total_viewers` stays every viewer: they share the upload).
    pub fn counts_for(&self, now: Instant, viewer: &K) -> Option<Track> {
        let Some(state) = self.viewers.get(viewer) else {
            return Some(Track::Top);
        };
        if state.wanted == Track::Low && !self.low_running {
            let waiting = state
                .demoted_at
                .is_some_and(|at| now.saturating_duration_since(at) < LOW_START_GRACE);
            return (!waiting).then_some(Track::Top);
        }
        let settling = state
            .moved_at
            .is_some_and(|at| now.saturating_duration_since(at) < SWITCH_SETTLE);
        (!settling).then_some(state.track(self.low_running))
    }

    /// Loss that drives `track`'s encoder, given each viewer's latest loss:
    /// the worst among the viewers that count for that track
    /// (`delivery::broadcast_loss`), so invariant 15 holds per track.
    pub fn track_loss<'k>(
        &self,
        now: Instant,
        track: Track,
        losses: impl IntoIterator<Item = (&'k K, f64)>,
    ) -> Option<f64>
    where
        K: 'k,
    {
        broadcast_loss(
            losses
                .into_iter()
                .filter(|(viewer, _)| self.counts_for(now, viewer) == Some(track))
                .map(|(_, loss)| loss),
        )
    }

    /// What to do with the low track's encoder now: start it when the first
    /// viewer needs it, stop it `LOW_LINGER` after the last one left it.
    pub fn low_encoder(&self, now: Instant) -> LowEncoder {
        match (self.low_running, self.low_needed()) {
            (false, false) => LowEncoder::Off,
            (false, true) => LowEncoder::Start,
            (true, true) => LowEncoder::Keep,
            (true, false) => {
                let idle_long = self
                    .low_idle_since
                    .is_some_and(|since| now.saturating_duration_since(since) >= LOW_LINGER);
                if idle_long {
                    LowEncoder::Stop
                } else {
                    LowEncoder::Keep
                }
            }
        }
    }

    /// The low track has its first keyframe: viewers waiting for it move
    /// over.
    pub fn low_started(&mut self, now: Instant) {
        self.low_running = true;
        self.low_idle_since = (!self.low_needed()).then_some(now);
        self.moved_with_low_track(now);
    }

    /// The low encoder stopped: viewers still wanting it fall back to the
    /// top track.
    pub fn low_stopped(&mut self, now: Instant) {
        self.low_running = false;
        self.low_idle_since = None;
        self.moved_with_low_track(now);
    }

    /// The low track started or stopped: the viewers that want it changed
    /// track.
    fn moved_with_low_track(&mut self, now: Instant) {
        for state in self.viewers.values_mut() {
            if state.wanted == Track::Low {
                state.moved_at = Some(now);
            }
        }
    }

    /// Bitrate to start the low encoder at: 4/5 of what the narrowest path
    /// among the viewers that need it carries, so they stop losing frames
    /// from its first keyframe on (the low track's controller climbs from
    /// there), and never above `LOW_MAX_KBPS`.
    pub fn low_start_kbps(&self) -> u32 {
        self.viewers
            .values()
            .filter(|state| state.wanted == Track::Low)
            .filter_map(|state| state.estimate_kbps)
            .min()
            .map_or(LOW_START_KBPS, |kbps| (u64::from(kbps) * 4 / 5) as u32)
            .min(LOW_MAX_KBPS)
    }
}
