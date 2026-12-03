//! Simulcast: a broadcast encodes a top track (the adaptive ladder) and, only
//! while some viewer needs it, a low track that stays at 60 fps. Each viewer
//! receives the track its path carries, so one friend on a slow relay no
//! longer drags four direct friends down to 270p, and each track's bitrate
//! still follows its own worst viewer (invariant 15, per track).
//!
//! The room below replays telemetry the way the sender sees it: once a
//! second each viewer reports the frames it lost on the track it receives.

use std::time::{Duration, Instant};

use janjinha_core::{
    preset::{PRESETS, Preset},
    quality::{Adaptive, Signals},
    route::Route,
    simulcast::{
        Allocator, LOW_MAX_KBPS, LowBlocked, LowEncoder, LowGate, TopEncoder, Track, TrackSwitch,
        ViewerReport, low_controller,
    },
};

/// Bitrate of the top track in these rooms: 1080p60 at Internet slow-start.
const TOP_KBPS: u32 = 4_500;
/// Lowest bitrate a track is ever encoded at (`quality`'s minimum).
const MIN_KBPS: u32 = 420;

struct Viewer {
    name: &'static str,
    path_kbps: u32,
    route: Route,
    /// Frame loss in the viewer's latest report.
    loss: f64,
}

/// A broadcast and its viewers, one telemetry report per viewer per second.
struct Room {
    allocator: Allocator<&'static str>,
    now: Instant,
    top_kbps: u32,
    low_kbps: u32,
    viewers: Vec<Viewer>,
    /// The sender estimates each path's capacity (congestion window over
    /// round-trip time) and the estimate is exact.
    measures_capacity: bool,
    /// The sender starts and stops the low encoder as the allocator says,
    /// and it is running by the next report.
    runs_low_encoder: bool,
}

impl Room {
    fn new() -> Self {
        Self {
            allocator: Allocator::new(),
            now: Instant::now(),
            top_kbps: TOP_KBPS,
            low_kbps: MIN_KBPS,
            viewers: Vec::new(),
            measures_capacity: false,
            runs_low_encoder: true,
        }
    }

    fn join(&mut self, name: &'static str, path_kbps: u32, route: Route) {
        self.viewers.push(Viewer {
            name,
            path_kbps,
            route,
            loss: 0.0,
        });
    }

    fn viewer(&mut self, name: &'static str) -> &mut Viewer {
        self.viewers
            .iter_mut()
            .find(|viewer| viewer.name == name)
            .expect("viewer in the room")
    }

    fn leave(&mut self, name: &'static str) {
        self.viewers.retain(|viewer| viewer.name != name);
        self.allocator.leave(self.now, &name);
    }

    fn track(&self, name: &'static str) -> Track {
        self.allocator.track(&name)
    }

    fn bitrate(&self, track: Track) -> u32 {
        match track {
            Track::Top => self.top_kbps,
            Track::Low => self.low_kbps,
        }
    }

    /// One second passes and every viewer reports. A path narrower than the
    /// track it receives cuts the tail of every GOP: the viewer loses that
    /// share of the frames and receives what the path carries.
    fn second(&mut self) {
        self.now += Duration::from_secs(1);
        for index in 0..self.viewers.len() {
            let (name, path_kbps, route) = {
                let viewer = &self.viewers[index];
                (viewer.name, viewer.path_kbps, viewer.route)
            };
            let sent = self.bitrate(self.allocator.track(&name));
            let loss = (1.0 - f64::from(path_kbps) / f64::from(sent)).max(0.0);
            self.viewers[index].loss = loss;
            let report = ViewerReport {
                route,
                loss: Some(loss),
                delivered_kbps: Some(path_kbps.min(sent)),
                capacity_kbps: self.measures_capacity.then_some(path_kbps),
            };
            self.allocator.report(self.now, name, report, self.top_kbps);
        }
        if self.runs_low_encoder {
            match self.allocator.low_encoder(self.now) {
                LowEncoder::Start => {
                    self.low_kbps = self.allocator.low_start_kbps().max(MIN_KBPS);
                    self.allocator.low_started(self.now);
                }
                LowEncoder::Stop => self.allocator.low_stopped(self.now),
                LowEncoder::Off | LowEncoder::Keep => {}
            }
        }
    }

    fn seconds(&mut self, count: u64) {
        for _ in 0..count {
            self.second();
        }
    }

    /// Loss that drives `track`'s encoder: its worst viewer's.
    fn loss_on(&self, track: Track) -> Option<f64> {
        let losses = self
            .viewers
            .iter()
            .map(|viewer| (&viewer.name, viewer.loss));
        self.allocator.track_loss(self.now, track, losses)
    }
}

/// The call that motivated simulcast: four friends on direct paths and one
/// on a slow relay.
fn four_direct_and_one_relayed() -> Room {
    let mut room = Room::new();
    for name in ["ana", "bia", "caio", "duda"] {
        room.join(name, 6_000, Route::Direct);
    }
    room.join("eli", 500, Route::Relay);
    room
}

#[test]
fn a_viewer_on_a_slow_relay_moves_to_the_low_track_and_four_direct_viewers_stay_on_top() {
    let mut room = four_direct_and_one_relayed();

    room.seconds(3);

    for name in ["ana", "bia", "caio", "duda"] {
        assert_eq!(room.track(name), Track::Top, "{name}");
    }
    assert_eq!(room.track("eli"), Track::Low);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Keep);
}

#[test]
fn until_the_low_encoder_runs_the_viewer_that_needs_it_stays_on_top() {
    let mut room = four_direct_and_one_relayed();
    room.runs_low_encoder = false;

    room.seconds(2);

    assert_eq!(room.allocator.wanted(&"eli"), Track::Low);
    assert_eq!(room.track("eli"), Track::Top);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Start);

    room.allocator.low_started(room.now);

    assert_eq!(room.track("eli"), Track::Low);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Keep);
}

#[test]
fn nobody_needing_the_low_track_leaves_the_low_encoder_off() {
    let mut room = Room::new();
    for name in ["ana", "bia", "caio"] {
        room.join(name, 6_000, Route::Direct);
    }

    room.seconds(30);

    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
    assert_eq!(room.track("ana"), Track::Top);
}

#[test]
fn each_encoder_hears_only_the_loss_its_own_viewers_saw_on_its_track() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;

    for second in 1..=60 {
        room.second();
        // Eli's first report shows 89% loss on the top track: it moves eli to
        // the low track and must not reach the top's controller, nor the low
        // one, which did not send those frames.
        assert_eq!(room.loss_on(Track::Top), Some(0.0), "top after {second} s");
        assert_eq!(
            room.loss_on(Track::Low).unwrap_or(0.0),
            0.0,
            "low after {second} s"
        );
    }
    assert_eq!(room.track("eli"), Track::Low);
}

#[test]
fn the_low_encoder_hears_its_viewer_once_it_receives_the_low_track() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.viewer("eli").path_kbps = 300; // narrower than the lowest bitrate

    room.seconds(10);

    let loss = room
        .loss_on(Track::Low)
        .expect("eli counts for the low track");
    assert!(
        (loss - (1.0 - 300.0 / 420.0)).abs() < 1e-9,
        "low loss {loss}"
    );
    assert_eq!(room.loss_on(Track::Top), Some(0.0));
}

#[test]
fn a_viewer_waiting_for_the_low_encoder_does_not_drag_the_top_track_down() {
    let mut room = four_direct_and_one_relayed();
    room.runs_low_encoder = false;

    for second in 1..=4 {
        room.second();
        assert_eq!(room.track("eli"), Track::Top);
        assert_eq!(room.loss_on(Track::Top), Some(0.0), "after {second} s");
    }
}

#[test]
fn if_the_low_encoder_never_starts_the_waiting_viewer_counts_for_top_again() {
    let mut room = four_direct_and_one_relayed();
    room.runs_low_encoder = false;

    room.seconds(10);

    // Eli still receives the top track: hiding its loss for good would leave
    // it stuttering at 5 fps with nobody adapting to it.
    let loss = room.loss_on(Track::Top).expect("top loss");
    assert!(loss > 0.8, "top loss {loss}");
}

#[test]
fn a_viewer_alone_on_a_slow_path_stays_on_top_and_needs_no_low_encoder() {
    let mut room = Room::new();
    room.join("eli", 500, Route::Relay);

    room.seconds(30);

    // The top track's controller lowers its bitrate for eli, as without
    // simulcast: a second encoder would serve nobody else.
    assert_eq!(room.track("eli"), Track::Top);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
    assert!(room.loss_on(Track::Top).is_some_and(|loss| loss > 0.8));
}

#[test]
fn viewers_who_all_lose_frames_stay_on_top_for_its_controller_to_cut() {
    // Too high a bitrate for everyone, or a full upload: nobody carries the
    // top track, so it is the track that must shrink.
    let mut room = Room::new();
    for name in ["ana", "bia", "caio"] {
        room.join(name, 3_000, Route::Direct);
    }

    room.seconds(30);

    for name in ["ana", "bia", "caio"] {
        assert_eq!(room.track(name), Track::Top, "{name}");
    }
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
}

#[test]
fn a_viewer_slightly_short_of_the_top_bitrate_shares_the_top_track() {
    // 4 Mb/s against 4.5 Mb/s: one cut of the top's bitrate fixes it, which
    // costs the others far less than 540p would cost her.
    let mut room = four_direct_and_one_relayed();
    room.viewer("ana").path_kbps = 4_000;
    room.measures_capacity = true;

    room.seconds(10);

    assert_eq!(room.track("ana"), Track::Top);
    let loss = room.loss_on(Track::Top).expect("top loss");
    assert!(
        (loss - (1.0 - 4_000.0 / 4_500.0)).abs() < 1e-9,
        "top loss {loss}"
    );
}

#[test]
fn a_recovered_viewer_moves_back_to_top_only_after_10_s_of_good_health() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);
    assert_eq!(room.track("eli"), Track::Low);

    room.viewer("eli").path_kbps = 6_000;
    for second in 1..=10 {
        room.second();
        assert_eq!(room.track("eli"), Track::Low, "moved up after {second} s");
    }
    room.second();

    assert_eq!(room.track("eli"), Track::Top);
}

#[test]
fn a_viewer_moves_up_only_once_the_top_track_fits_in_80_percent_of_its_estimate() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);

    // 80% of 5 Mb/s is 4 Mb/s, short of the 4.5 Mb/s top track: encoders
    // overshoot their target in bursts, and the estimate is noisy.
    room.viewer("eli").path_kbps = 5_000;
    room.seconds(60);
    assert_eq!(room.track("eli"), Track::Low);

    room.viewer("eli").path_kbps = 5_700;
    room.seconds(11);
    assert_eq!(room.track("eli"), Track::Top);
}

#[test]
fn a_viewer_whose_path_narrows_moves_down_at_once() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);
    assert_eq!(room.track("ana"), Track::Top);

    room.viewer("ana").path_kbps = 1_000;
    room.second();

    assert_eq!(room.track("ana"), Track::Low);
}

#[test]
fn a_low_estimate_alone_does_not_move_down_a_viewer_that_loses_nothing() {
    // A still screen: the encoder sends a fraction of its target and the
    // congestion window, which only grows when the sender has data to
    // send, says the path is narrow. Only lost frames prove it.
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);

    let still = ViewerReport {
        route: Route::Direct,
        loss: Some(0.0),
        delivered_kbps: Some(300),
        capacity_kbps: Some(900),
    };
    room.allocator.report(room.now, "ana", still, TOP_KBPS);

    assert_eq!(room.track("ana"), Track::Top);
}

/// Seconds at which `name` moved up to the top track during `seconds`.
fn moves_up(room: &mut Room, name: &'static str, seconds: u64) -> Vec<u64> {
    let mut moves = Vec::new();
    let mut previous = room.allocator.wanted(&name);
    for second in 1..=seconds {
        room.second();
        let wanted = room.allocator.wanted(&name);
        if previous == Track::Low && wanted == Track::Top {
            moves.push(second);
        }
        previous = wanted;
    }
    moves
}

#[test]
fn without_an_estimate_a_viewer_retries_the_top_track_less_and_less_often() {
    // Nothing tells the sender what eli's relay could carry, so moving up is
    // the probe; it fails every time on 0.5 Mb/s.
    let mut room = four_direct_and_one_relayed();

    let moves = moves_up(&mut room, "eli", 600);

    // After 10 s, then 1, 2 and 4 min apart: four tries in ten minutes,
    // not one every 12 s.
    assert_eq!(moves.len(), 4, "moved up at {moves:?} s");
    let gaps: Vec<u64> = moves.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        gaps.windows(2).all(|pair| pair[1] > pair[0]),
        "gaps {gaps:?}"
    );
    assert!(gaps[0] >= 60, "gaps {gaps:?}");
}

#[test]
fn a_failed_move_up_never_reaches_the_top_tracks_controller() {
    let mut room = four_direct_and_one_relayed();

    for second in 1..=600 {
        room.second();
        assert_eq!(room.loss_on(Track::Top), Some(0.0), "after {second} s");
    }
}

#[test]
fn a_route_switch_forgets_the_failed_moves_up_of_the_old_path() {
    // Same five minutes in both rooms: eli's tries fail on the relay and
    // its next one is minutes away.
    let mut stays_relayed = four_direct_and_one_relayed();
    let mut goes_direct = four_direct_and_one_relayed();
    stays_relayed.seconds(300);
    goes_direct.seconds(300);

    stays_relayed.viewer("eli").path_kbps = 6_000;
    goes_direct.viewer("eli").path_kbps = 6_000;
    goes_direct.viewer("eli").route = Route::Direct;
    stays_relayed.seconds(11);
    goes_direct.seconds(11);

    assert_eq!(goes_direct.track("eli"), Track::Top);
    assert_eq!(stays_relayed.track("eli"), Track::Low);
}

#[test]
fn the_low_encoder_stops_after_2_minutes_with_nobody_on_it() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);
    room.leave("eli");
    room.runs_low_encoder = false;

    for second in 1..=119 {
        room.second();
        assert_eq!(
            room.allocator.low_encoder(room.now),
            LowEncoder::Keep,
            "after {second} s"
        );
    }
    room.second();
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Stop);

    room.allocator.low_stopped(room.now);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
}

#[test]
fn a_viewer_that_needs_the_low_track_again_within_2_minutes_gets_it_at_once() {
    let mut room = four_direct_and_one_relayed();
    room.measures_capacity = true;
    room.seconds(10);
    room.viewer("eli").path_kbps = 6_000;
    room.seconds(11);
    assert_eq!(room.track("eli"), Track::Top);

    room.seconds(60);
    room.viewer("eli").path_kbps = 500;
    room.second();

    assert_eq!(room.track("eli"), Track::Low);
}

#[test]
fn the_low_encoder_starts_at_what_its_viewer_received_and_at_most_2_5_mbps() {
    let mut room = four_direct_and_one_relayed();
    room.runs_low_encoder = false;
    room.second();
    // 80% of the 0.5 Mb/s eli received while losing frames on top.
    assert_eq!(room.allocator.low_start_kbps(), 400);

    let mut room = Room::new();
    room.top_kbps = 8_000;
    room.runs_low_encoder = false;
    room.join("ana", 20_000, Route::Direct);
    room.join("bia", 5_000, Route::Direct);
    room.second();
    assert_eq!(room.allocator.wanted(&"bia"), Track::Low);
    assert_eq!(room.allocator.low_start_kbps(), 2_500);
}

#[test]
fn a_viewer_that_stopped_reporting_does_not_count_as_carrying_top() {
    let mut room = Room::new();
    room.join("ana", 6_000, Route::Direct);
    room.second();
    room.viewers.clear(); // ana's telemetry stalls for 10 s
    room.seconds(10);
    room.join("eli", 500, Route::Relay);

    room.seconds(20);

    assert_eq!(room.track("eli"), Track::Top);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
}

#[test]
fn an_older_viewer_that_can_only_receive_top_still_shows_the_top_track_fits_its_path() {
    // Ana runs a version without simulcast: she only ever gets the top
    // track, but her clean direct path still tells the allocator the top
    // track is not too big for everyone.
    let mut room = Room::new();
    room.join("ana", 6_000, Route::Direct);
    room.join("eli", 500, Route::Relay);
    room.allocator.pin_top(room.now, "ana");

    room.seconds(3);

    assert_eq!(room.track("ana"), Track::Top);
    assert_eq!(room.track("eli"), Track::Low);
}

#[test]
fn an_older_viewer_on_a_slow_path_stays_on_top_for_its_controller_to_cut() {
    let mut room = four_direct_and_one_relayed();
    room.allocator.pin_top(room.now, "eli");

    room.seconds(30);

    // As before simulcast: eli cannot switch, so the top track adapts to it
    // and no low encoder starts for nobody.
    assert_eq!(room.track("eli"), Track::Top);
    assert_eq!(room.allocator.wanted(&"eli"), Track::Top);
    assert_eq!(room.allocator.low_encoder(room.now), LowEncoder::Off);
    assert!(room.loss_on(Track::Top).is_some_and(|loss| loss > 0.8));
}

/// The low track's encoder and its bitrate controller, driven the way
/// `Broadcast::monitor` drives the top one: a sample every 2 s from a single
/// viewer, on a path that cuts the tail of every GOP it cannot carry.
struct LowTrack {
    pcc: Adaptive,
    nominal: Preset,
    encoding: Preset,
    now: Instant,
}

impl LowTrack {
    fn start_at(kbps: u32) -> Self {
        let nominal = PRESETS
            .iter()
            .copied()
            .find(|preset| preset.id == "1080p60")
            .expect("1080p60 preset");
        let now = Instant::now();
        let pcc = low_controller(Some(100_000), kbps, now);
        Self {
            encoding: pcc.profile(nominal),
            pcc,
            nominal,
            now,
        }
    }

    fn rung(&self) -> (u32, u32, u32) {
        (self.encoding.width, self.encoding.height, self.encoding.fps)
    }

    fn sample(&mut self, path_kbps: u32) {
        let fps = self.encoding.fps;
        let loss = (1.0 - f64::from(path_kbps) / f64::from(self.pcc.target_kbps)).max(0.0);
        self.now += Duration::from_secs(2);
        let change = self.pcc.adjust_pcc(
            self.now,
            Signals {
                viewers: 1,
                total_viewers: 1,
                loss_rate: Some(loss),
                rtt_ms: Some(80.0),
                capture_fps: Some(fps),
                encoded_fps: Some(fps),
                target_fps: fps,
                ..Signals::default()
            },
        );
        if change.is_some() {
            self.encoding = self.pcc.profile(self.nominal);
        }
    }
}

#[test]
fn the_low_track_starts_on_the_rung_its_start_bitrate_keeps() {
    assert_eq!(LowTrack::start_at(400).rung(), (480, 270, 60));
    assert_eq!(LowTrack::start_at(1_000).rung(), (640, 360, 60));
    assert_eq!(LowTrack::start_at(1_400).rung(), (960, 540, 60));
    assert_eq!(LowTrack::start_at(6_000).rung(), (960, 540, 60));
    assert_eq!(LowTrack::start_at(6_000).pcc.target_kbps, LOW_MAX_KBPS);
}

#[test]
fn the_low_track_climbs_to_540p60_and_no_higher() {
    let mut low = LowTrack::start_at(400);

    for second in (2..=600).step_by(2) {
        low.sample(50_000);
        let (_, height, fps) = low.rung();
        assert!(height <= 540, "{height}p after {second} s");
        assert_eq!(fps, 60, "after {second} s");
        assert!(
            low.pcc.target_kbps <= LOW_MAX_KBPS,
            "{} kb/s",
            low.pcc.target_kbps
        );
    }

    assert_eq!(low.rung(), (960, 540, 60));
    assert_eq!(low.pcc.target_kbps, LOW_MAX_KBPS);
}

#[test]
fn the_network_never_takes_the_low_tracks_60_fps() {
    // A path narrower than the lowest bitrate: only resolution gives way.
    let mut low = LowTrack::start_at(1_400);

    for second in (2..=300).step_by(2) {
        low.sample(200);
        assert_eq!(low.rung().2, 60, "after {second} s");
    }

    assert_eq!(low.rung(), (480, 270, 60));
}

/// One frame of a simulcast broadcast as the sender pushes it: its track,
/// its group at the source (both tracks draw from one counter) and whether
/// it is a keyframe.
type Pushed = (Track, u64, bool);

/// Both tracks as the sender pushes them, interleaved: a GOP of three
/// frames per track, the low track's groups numbered between the top's.
fn interleaved(gops: u64) -> Vec<Pushed> {
    let mut frames = Vec::new();
    for gop in 0..gops {
        for (track, group) in [(Track::Top, 2 * gop + 1), (Track::Low, 2 * gop + 2)] {
            for frame in 0..3 {
                frames.push((track, group, frame == 0));
            }
        }
    }
    frames
}

/// What one viewer is sent of `frames`: each frame's track and the group it
/// gets it in.
fn sent(switch: &mut TrackSwitch, frames: &[Pushed]) -> Vec<(Track, u64)> {
    frames
        .iter()
        .filter_map(|&(track, group, keyframe)| {
            switch
                .admit(track, group, keyframe)
                .map(|group| (track, group))
        })
        .collect()
}

#[test]
fn a_viewer_is_sent_only_its_tracks_frames_in_consecutive_groups() {
    let mut switch = TrackSwitch::default();

    let got = sent(&mut switch, &interleaved(3));

    // The low track's groups sit between the top's at the source; the
    // viewer still sees 1, 2, 3: a gap would look like a lost GOP.
    let expected: Vec<(Track, u64)> = [1, 2, 3]
        .into_iter()
        .flat_map(|group| [(Track::Top, group); 3])
        .collect();
    assert_eq!(got, expected);
}

#[test]
fn a_viewer_changes_track_at_the_next_keyframe_of_the_new_track() {
    let mut switch = TrackSwitch::default();
    let frames = interleaved(3);
    let (first_gop, rest) = frames.split_at(4); // top's GOP and the low keyframe
    assert_eq!(sent(&mut switch, first_gop).len(), 3);

    // Moved down in the middle of the low track's GOP: its deltas cannot be
    // decoded without their keyframe, so the top track flows until the low
    // track's next keyframe.
    assert!(switch.want(Track::Low));
    assert!(!switch.want(Track::Low), "already moving there");
    let got = sent(&mut switch, rest);

    assert_eq!(switch.current(), Track::Low);
    assert_eq!(
        got,
        [
            (Track::Top, 2),
            (Track::Top, 2),
            (Track::Top, 2),
            (Track::Low, 3),
            (Track::Low, 3),
            (Track::Low, 3),
            (Track::Low, 4),
            (Track::Low, 4),
            (Track::Low, 4),
        ]
    );
}

#[test]
fn group_numbers_keep_rising_across_moves_both_ways() {
    let mut switch = TrackSwitch::default();
    let frames = interleaved(6);
    let mut got = Vec::new();
    for (index, gops) in frames.chunks(6).enumerate() {
        switch.want(if index % 2 == 0 {
            Track::Low
        } else {
            Track::Top
        });
        got.extend(sent(&mut switch, gops));
    }

    let groups: Vec<u64> = got.iter().map(|&(_, group)| group).collect();
    assert_eq!(groups.first(), Some(&1));
    assert!(
        groups
            .windows(2)
            .all(|pair| pair[1] == pair[0] || pair[1] == pair[0] + 1),
        "{got:?}"
    );
    let moves = got.windows(2).filter(|pair| pair[0].0 != pair[1].0).count();
    assert_eq!(moves, 6, "{got:?}");
}

#[test]
fn a_late_frame_of_a_replaced_group_is_not_sent() {
    // A forwarded broadcast's frames can arrive out of order across groups.
    let mut switch = TrackSwitch::default();
    assert_eq!(switch.admit(Track::Top, 7, true), Some(1));
    assert_eq!(switch.admit(Track::Top, 8, true), Some(2));

    assert_eq!(switch.admit(Track::Top, 7, false), None);
    assert_eq!(switch.admit(Track::Top, 8, false), Some(2));
}

fn preset(id: &str) -> Preset {
    PRESETS
        .iter()
        .copied()
        .find(|preset| preset.id == id)
        .expect("preset")
}

/// A 1080p60 broadcast whose top encoder keeps up with a 60 fps source.
fn healthy_top() -> TopEncoder {
    TopEncoder {
        nominal: preset("1080p60"),
        rung: 0,
        fps_capped: false,
        capture_fps: Some(60),
        encoded_fps: Some(60),
        target_fps: 60,
    }
}

/// The top encoder makes `encoded_fps` of the 60 frames the source delivers.
fn top_behind_at(encoded_fps: u32) -> TopEncoder {
    TopEncoder {
        encoded_fps: Some(encoded_fps),
        ..healthy_top()
    }
}

/// The monitor checks the gate once a second while `top` holds; returns
/// the seconds at which it blocked the low encoder (which then stops).
fn blocked_seconds(
    gate: &mut LowGate,
    now: &mut Instant,
    running: &mut bool,
    seconds: u64,
    top: TopEncoder,
) -> Vec<u64> {
    let mut blocked = Vec::new();
    for second in 1..=seconds {
        *now += Duration::from_secs(1);
        let verdict = gate.check(*now, top, *running);
        if verdict.is_some() {
            blocked.push(second);
        }
        *running = verdict.is_none();
    }
    blocked
}

/// The low track encodes the codec it started with. When the broadcast
/// changes codec it stops once, so its viewers move to the top track's new
/// codec, and may start again at once in the new codec: a codec change is
/// no failure and costs no wait.
#[test]
fn a_codec_change_stops_a_running_low_track_once_without_a_wait() {
    let mut gate = LowGate::default();
    let now = Instant::now();
    assert_eq!(gate.check(now, healthy_top(), true), None);

    gate.codec_changed();
    assert_eq!(
        gate.check(now, healthy_top(), true),
        Some(LowBlocked::CodecChanged)
    );
    let later = now + Duration::from_secs(1);
    assert_eq!(gate.check(later, healthy_top(), false), None);
    assert_eq!(gate.check(later, healthy_top(), true), None);
}

/// A codec change while no low track runs has nothing to stop, and must not
/// stop the next low track, which starts in the new codec.
#[test]
fn a_codec_change_without_a_low_track_stops_nothing_later() {
    let mut gate = LowGate::default();
    let now = Instant::now();
    gate.codec_changed();
    assert_eq!(gate.check(now, healthy_top(), false), None);
    assert_eq!(gate.check(now, healthy_top(), true), None);
}

#[test]
fn the_low_encoder_runs_beside_a_top_encoder_with_frames_to_spare() {
    let mut gate = LowGate::default();

    assert_eq!(gate.check(Instant::now(), healthy_top(), false), None);
    // 720p60 on top still leaves room for a 540p60 low track.
    let top = TopEncoder {
        rung: 1,
        ..healthy_top()
    };
    assert_eq!(gate.check(Instant::now(), top, true), None);
}

#[test]
fn no_low_track_while_the_top_is_no_bigger_than_the_low_one() {
    let mut gate = LowGate::default();
    let at_540p = TopEncoder {
        rung: 2,
        ..healthy_top()
    };
    let small_broadcast = TopEncoder {
        nominal: preset("720p30"),
        rung: 0,
        target_fps: 30,
        capture_fps: Some(30),
        encoded_fps: Some(30),
        ..healthy_top()
    };
    let now = Instant::now();

    assert_eq!(
        gate.check(now, at_540p, false),
        Some(LowBlocked::TopTooSmall)
    );
    assert_eq!(
        gate.check(now, at_540p, true),
        Some(LowBlocked::TopTooSmall)
    );
    // 720p on top is still bigger than the low track's 540p.
    assert_eq!(gate.check(now, small_broadcast, false), None);
    let tiny = TopEncoder {
        rung: 2,
        ..small_broadcast
    };
    assert_eq!(gate.check(now, tiny, false), Some(LowBlocked::TopTooSmall));
}

#[test]
fn no_low_encoder_starts_while_the_top_encoder_is_behind_or_held_at_30_fps() {
    let mut gate = LowGate::default();
    let capped = TopEncoder {
        fps_capped: true,
        target_fps: 30,
        encoded_fps: Some(30),
        ..healthy_top()
    };
    let now = Instant::now();

    assert_eq!(
        gate.check(now, top_behind_at(50), false),
        Some(LowBlocked::TopBehind)
    );
    assert_eq!(gate.check(now, capped, false), Some(LowBlocked::TopCapped));
    assert_eq!(gate.check(now, capped, true), Some(LowBlocked::TopCapped));
}

#[test]
fn a_source_that_delivers_fewer_frames_is_not_a_busy_encoder() {
    // A game running at 45 fps, or a still screen: the encoder keeps up with
    // every frame it is given.
    let mut gate = LowGate::default();
    let game = TopEncoder {
        capture_fps: Some(45),
        encoded_fps: Some(45),
        ..healthy_top()
    };
    let still = TopEncoder {
        capture_fps: Some(2),
        encoded_fps: None,
        ..healthy_top()
    };

    assert_eq!(gate.check(Instant::now(), game, false), None);
    assert_eq!(gate.check(Instant::now(), still, false), None);
}

#[test]
fn a_moment_behind_does_not_stop_the_low_encoder() {
    let mut gate = LowGate::default();
    let (mut now, mut running) = (Instant::now(), true);

    let blocked = blocked_seconds(&mut gate, &mut now, &mut running, 3, top_behind_at(50));
    assert!(blocked.is_empty(), "blocked at {blocked:?} s");
    let blocked = blocked_seconds(&mut gate, &mut now, &mut running, 60, healthy_top());
    assert!(blocked.is_empty(), "blocked at {blocked:?} s");
}

#[test]
fn a_low_encoder_that_leaves_the_top_behind_stops_and_waits_longer_each_time() {
    let mut gate = LowGate::default();
    let (mut now, mut running) = (Instant::now(), true);

    // The second encoder leaves the top encoder short of frames: it stops
    // once the top has been behind for 4 s, and nothing starts it again for
    // 2 minutes (the top recovers 5 s after it stopped).
    let blocked = blocked_seconds(&mut gate, &mut now, &mut running, 10, top_behind_at(50));
    assert_eq!(blocked.first(), Some(&5), "blocked at {blocked:?} s");
    assert!(!running);
    let first_wait = blocked_seconds(&mut gate, &mut now, &mut running, 600, healthy_top());
    assert_eq!(first_wait.len(), 120 - 6, "waited {} s", first_wait.len());
    assert!(running);

    // It does it again: the next wait is twice as long.
    blocked_seconds(&mut gate, &mut now, &mut running, 10, top_behind_at(50));
    assert!(!running);
    let second_wait = blocked_seconds(&mut gate, &mut now, &mut running, 600, healthy_top());
    assert_eq!(second_wait.len(), 240 - 6, "waited {} s", second_wait.len());
}

#[test]
fn a_low_encoder_that_then_ran_10_minutes_without_trouble_waits_2_minutes_again() {
    let mut gate = LowGate::default();
    let (mut now, mut running) = (Instant::now(), true);
    blocked_seconds(&mut gate, &mut now, &mut running, 10, top_behind_at(50));
    blocked_seconds(&mut gate, &mut now, &mut running, 1_000, healthy_top());
    assert!(running);

    blocked_seconds(&mut gate, &mut now, &mut running, 10, top_behind_at(50));
    let wait = blocked_seconds(&mut gate, &mut now, &mut running, 600, healthy_top());

    assert_eq!(wait.len(), 120 - 6, "waited {} s", wait.len());
}

#[test]
fn a_low_encoder_that_fails_to_start_waits_before_the_next_try() {
    let mut gate = LowGate::default();
    let now = Instant::now();

    gate.failed(now);

    assert_eq!(
        gate.check(now + Duration::from_secs(119), healthy_top(), false),
        Some(LowBlocked::Waiting)
    );
    assert_eq!(
        gate.check(now + Duration::from_secs(120), healthy_top(), false),
        None
    );
}
