//! Behavior of the automatic quality ladder over an Internet path, driven the
//! way `Broadcast::monitor` drives it: one sample every 2 s, with the clock
//! injected so a minute of streaming replays instantly.

use std::time::{Duration, Instant};

use janjinha_core::{
    codec::VideoFormat,
    preset::{PRESETS, Preset},
    quality::{Adaptive, Quality, Signals},
};

const SAMPLE_EVERY: Duration = Duration::from_secs(2);

/// One broadcast with a single viewer and plenty of measured upload.
struct Stream {
    pcc: Adaptive,
    nominal: Preset,
    /// What the pipeline encodes: it only changes when the controller
    /// returns an adaptation, as in `Broadcast::monitor`.
    encoding: Preset,
    now: Instant,
    viewers: usize,
}

impl Stream {
    /// Starts a 1080p60 broadcast over the Internet (slow-start enabled).
    fn internet_1080p60() -> Self {
        let nominal = PRESETS
            .iter()
            .copied()
            .find(|preset| preset.id == "1080p60")
            .expect("1080p60 preset");
        let now = Instant::now();
        let mut pcc = Adaptive::new(
            Quality::Auto {
                upload_kbps: Some(100_000),
            },
            nominal.kbps,
            now,
        );
        pcc.enable_internet_slow_start();
        Self {
            encoding: pcc.profile(nominal),
            pcc,
            nominal,
            now,
            viewers: 1,
        }
    }

    /// The same broadcast encoded in `format`.
    fn in_format(mut self, format: VideoFormat) -> Self {
        self.pcc.set_format(format);
        self
    }

    /// The resolution and frame rate currently being encoded.
    fn rung(&self) -> (u32, u32, u32) {
        (self.encoding.width, self.encoding.height, self.encoding.fps)
    }

    /// Feeds one monitor sample; the encoder keeps up with the current rung.
    fn sample(&mut self, loss: f64, rtt_ms: f64) {
        let target_fps = self.rung().2;
        self.feed(loss, rtt_ms, target_fps, target_fps, false);
    }

    /// Feeds one clean-network sample: the source delivers the rung's frame
    /// rate and the encoder produces `encoded_fps`.
    fn encoder_at(&mut self, encoded_fps: u32) {
        let target_fps = self.rung().2;
        self.feed(0.0, 80.0, target_fps, encoded_fps, false);
    }

    /// Feeds one clean-network sample from an encoder that cannot exceed
    /// `max_fps`, flagging "below the floor" exactly as `Broadcast::monitor`
    /// does (encoded under 2/3 of the target while the source delivers).
    fn encoder_capped_at(&mut self, max_fps: u32) {
        let target_fps = self.rung().2;
        let encoded_fps = target_fps.min(max_fps);
        let below_floor = encoded_fps < target_fps * 2 / 3;
        self.feed(0.0, 80.0, target_fps, encoded_fps, below_floor);
    }

    /// Feeds one clean-network sample from a hardware-limited encoder: it
    /// encodes `megapixels_per_s`, so a smaller frame means more frames.
    fn encoder_with_capacity(&mut self, megapixels_per_s: f64) {
        let (width, height, target_fps) = self.rung();
        let frame = f64::from(width * height) / 1e6;
        let encoded_fps = target_fps.min((megapixels_per_s / frame) as u32);
        let below_floor = encoded_fps < target_fps * 2 / 3;
        self.feed(0.0, 80.0, target_fps, encoded_fps, below_floor);
    }

    /// Feeds one clean-network sample where the source itself only delivers
    /// `source_fps` and the encoder keeps up with it.
    fn source_at(&mut self, source_fps: u32) {
        self.feed(0.0, 80.0, source_fps, source_fps, false);
    }

    fn feed(
        &mut self,
        loss: f64,
        rtt_ms: f64,
        capture_fps: u32,
        encoded_fps: u32,
        below_fps_floor: bool,
    ) {
        let target_fps = self.rung().2;
        self.now += SAMPLE_EVERY;
        let change = self.pcc.adjust_pcc(
            self.now,
            Signals {
                viewers: self.viewers,
                total_viewers: self.viewers,
                loss_rate: Some(loss),
                rtt_ms: Some(rtt_ms),
                below_fps_floor,
                capture_fps: Some(capture_fps),
                encoded_fps: Some(encoded_fps),
                target_fps,
                ..Signals::default()
            },
        );
        if change.is_some() {
            self.encoding = self.pcc.profile(self.nominal);
        }
    }

    fn clean_for(&mut self, duration: Duration) {
        for _ in 0..duration.as_secs() / SAMPLE_EVERY.as_secs() {
            self.sample(0.0, 80.0);
        }
    }
}

#[test]
fn a_freshly_promoted_rung_survives_one_rtt_bump() {
    let mut stream = Stream::internet_1080p60();
    for _ in 0..12 {
        stream.sample(0.5, 500.0); // severe congestion: bottom of the ladder
    }
    assert_eq!(stream.rung(), (480, 270, 60), "the network alone never costs 60 fps");
    let mut waited = Duration::ZERO;
    while stream.rung() != (640, 360, 60) {
        assert!(waited < Duration::from_secs(120), "never climbed to 360p");
        stream.clean_for(SAMPLE_EVERY);
        waited += SAMPLE_EVERY;
    }

    // Queueing delay builds up for a moment (no loss), then drains.
    for rtt_ms in [400.0, 800.0, 1_400.0] {
        stream.sample(0.0, rtt_ms);
    }
    stream.clean_for(Duration::from_secs(8));

    assert_eq!(stream.rung(), (640, 360, 60));
}

#[test]
fn one_congestion_cut_after_internet_slow_start_keeps_1080p60() {
    let mut stream = Stream::internet_1080p60();

    stream.sample(0.05, 80.0); // a single 5% group-loss report
    assert!(stream.pcc.target_kbps < 4_500, "the cut lowers the bitrate");
    stream.clean_for(Duration::from_secs(8));

    assert_eq!(stream.rung(), (1920, 1080, 60));
}

#[test]
fn an_encoder_stuck_between_40_and_55_fps_keeps_60_fps_at_720p() {
    let mut stream = Stream::internet_1080p60();

    for _ in 0..6 {
        stream.encoder_at(45); // 12 s at 45/60 fps: above the 40 fps floor
    }

    // 720p60 is fewer pixels per second than 1080p30: the encoder gets
    // the same relief and the viewers keep 60 fps.
    assert_eq!(stream.rung(), (1280, 720, 60));
}

#[test]
fn a_source_that_only_delivers_45_fps_keeps_the_60_fps_rung() {
    let mut stream = Stream::internet_1080p60();

    for second in (2..=30).step_by(2) {
        stream.source_at(45); // the encoder keeps up with every frame
        assert_eq!(stream.rung(), (1920, 1080, 60), "after {second} s");
    }
}

#[test]
fn an_encoder_short_of_pixels_keeps_60_fps_at_a_lower_resolution() {
    // 1080p60 is 124 Mpx/s, 720p60 55 and 540p60 31. At 45 Mpx/s the
    // encoder also falls short at 720p60 (48 fps), but it made 21 at 1080p:
    // the smaller frames did help, so 540p60 is next, not 30 fps.
    for (megapixels_per_s, rung) in [(70.0, (1280, 720, 60)), (45.0, (960, 540, 60))] {
        let mut stream = Stream::internet_1080p60();
        for _ in (2..=60).step_by(2) {
            stream.encoder_with_capacity(megapixels_per_s);
        }
        assert_eq!(stream.rung(), rung, "{megapixels_per_s} Mpx/s");

        for second in (62..=300).step_by(2) {
            stream.encoder_with_capacity(megapixels_per_s);
            assert_eq!(
                stream.rung().2,
                60,
                "{megapixels_per_s} Mpx/s: dropped to 30 fps after {second} s"
            );
        }
    }
}

#[test]
fn an_encoder_that_makes_as_many_frames_at_any_size_settles_at_1080p30() {
    // A game holding the GPU caps the frames, whatever their size: a smaller
    // resolution does not help, half the frame rate does.
    for max_fps in [45, 35] {
        let mut stream = Stream::internet_1080p60();
        let mut settled_at = None;
        for second in (2..=180).step_by(2) {
            stream.encoder_capped_at(max_fps);
            if settled_at.is_none() && stream.rung() == (1920, 1080, 30) {
                settled_at = Some(second);
            }
            if let Some(at) = settled_at
                && second - at < 120
            {
                assert_eq!(
                    stream.rung(),
                    (1920, 1080, 30),
                    "{max_fps} fps encoder: left 1080p30 {} s after settling",
                    second - at
                );
            }
        }
        assert!(
            settled_at.is_some_and(|at| at <= 40),
            "{max_fps} fps encoder: settled at {settled_at:?} s, now {:?}",
            stream.rung()
        );
        assert!(stream.pcc.fps_capped(), "{max_fps} fps encoder");
    }
}

#[test]
fn repeated_encoder_failures_at_a_rung_back_off_longer_each_time() {
    let mut stream = Stream::internet_1080p60();
    let mut retries = 0;
    let mut rung = stream.rung();
    for _ in (2..=600).step_by(2) {
        stream.encoder_capped_at(45);
        if stream.rung() == (1920, 1080, 60) && rung != stream.rung() {
            retries += 1;
        }
        rung = stream.rung();
    }
    // Retry windows of 2, 4, 8 min: at most two retries in 10 minutes.
    assert!(retries <= 2, "1080p60 retried {retries} times in 10 minutes");
}

#[test]
fn when_the_game_lets_go_of_the_encoder_60_fps_comes_back() {
    let mut stream = Stream::internet_1080p60();
    for _ in (2..=60).step_by(2) {
        stream.encoder_capped_at(45);
    }
    assert_eq!(stream.rung(), (1920, 1080, 30));

    // A loading screen: the encoder keeps up with whatever it is given.
    let mut waited = 0;
    while stream.rung() != (1920, 1080, 60) {
        assert!(waited <= 180, "still at {:?} after {waited} s", stream.rung());
        stream.encoder_with_capacity(1_000.0);
        waited += 2;
    }
    assert!(!stream.pcc.fps_capped());
}

#[test]
fn a_viewer_losing_frames_gets_a_lower_bitrate_even_while_the_encoder_is_behind() {
    let mut stream = Stream::internet_1080p60();
    let start = stream.pcc.target_kbps;

    // The game also loads the encoder (45 of 60 fps) while a relayed viewer
    // receives only 15% of the frames sent to it.
    for _ in 0..3 {
        stream.feed(0.85, 20.0, 60, 45, false);
    }

    assert!(
        stream.pcc.target_kbps < start * 3 / 4,
        "bitrate stayed at {} kb/s (started at {start})",
        stream.pcc.target_kbps
    );
}

/// Highest bitrate recovery gives a resolution before promoting out of it.
fn rung_ceiling_kbps((_, height, _): (u32, u32, u32)) -> u32 {
    match height {
        1080 => u32::MAX,
        720 => 4_500,
        540 => 2_500,
        360 => 1_400,
        _ => 700,
    }
}

#[test]
fn stepping_down_for_the_encoder_also_lowers_the_bitrate_to_the_smaller_rung() {
    let mut stream = Stream::internet_1080p60();
    stream.clean_for(Duration::from_secs(60));
    assert!(stream.pcc.target_kbps >= 7_000, "climbed to {}", stream.pcc.target_kbps);

    // A game takes the machine: the encoder manages 15 fps at every size.
    for _ in 0..60 {
        stream.encoder_capped_at(15);
        let rung = stream.rung();
        assert!(
            stream.pcc.target_kbps <= rung_ceiling_kbps(rung),
            "{}p{} still sent at {} kb/s",
            rung.1,
            rung.2,
            stream.pcc.target_kbps
        );
    }
    assert_eq!(stream.rung(), (480, 270, 30));
}

/// Frame loss a viewer reports when the bitrate exceeds what its path
/// carries: only the start of each GOP fits, the tail is cut.
fn frame_loss_on(path_kbps: f64, target_kbps: u32) -> f64 {
    (1.0 - path_kbps / f64::from(target_kbps)).max(0.0)
}

#[test]
fn a_viewer_on_a_900_kbps_path_keeps_full_frame_rate_after_settling() {
    let mut stream = Stream::internet_1080p60();
    let mut lossy = Vec::new();
    for second in (2..=600).step_by(2) {
        let loss = frame_loss_on(900.0, stream.pcc.target_kbps);
        if second > 60 && loss > 0.0 {
            lossy.push(second);
        }
        stream.sample(loss, 30.0);
    }

    // After the first minute the viewer may lose frames in at most one
    // 2-second sample per minute while the bitrate probes for more.
    assert!(lossy.len() <= 9, "frames lost at {lossy:?} s");
    assert_eq!(stream.rung().2, 60, "settled at {:?}", stream.rung());
}

/// Where a single viewer on a `path_kbps` path settles after ten minutes.
fn settles_on(mut stream: Stream, path_kbps: f64) -> (u32, u32, u32) {
    for _ in (2..=600).step_by(2) {
        let loss = frame_loss_on(path_kbps, stream.pcc.target_kbps);
        stream.sample(loss, 30.0);
    }
    stream.rung()
}

#[test]
fn hevc_and_av1_give_a_narrow_path_a_higher_resolution_than_h264() {
    let h264 = settles_on(Stream::internet_1080p60(), 1_200.0);
    let hevc = settles_on(Stream::internet_1080p60().in_format(VideoFormat::H265), 1_200.0);
    assert_eq!((h264, hevc), ((640, 360, 60), (960, 540, 60)));

    let h264 = settles_on(Stream::internet_1080p60(), 900.0);
    let av1 = settles_on(Stream::internet_1080p60().in_format(VideoFormat::Av1), 900.0);
    assert_eq!((h264, av1), ((640, 360, 60), (960, 540, 60)));
}

#[test]
fn when_the_viewer_on_the_narrow_path_leaves_the_bitrate_climbs_again() {
    let mut stream = Stream::internet_1080p60();
    stream.viewers = 2;
    for _ in (2..=300).step_by(2) {
        let loss = frame_loss_on(900.0, stream.pcc.target_kbps);
        stream.sample(loss, 30.0);
    }
    assert!(stream.pcc.target_kbps < 1_000);

    stream.viewers = 1; // the relayed viewer leaves; the other path is wide
    stream.clean_for(Duration::from_secs(60));

    assert!(
        stream.pcc.target_kbps >= 2_000,
        "still at {} kb/s a minute later",
        stream.pcc.target_kbps
    );
}
