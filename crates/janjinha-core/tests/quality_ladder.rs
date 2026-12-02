//! Behavior of the automatic quality ladder over an Internet path, driven the
//! way `Broadcast::monitor` drives it: one sample every 2 s, with the clock
//! injected so a minute of streaming replays instantly.

use std::time::{Duration, Instant};

use janjinha_core::{
    preset::{PRESETS, Preset},
    quality::{Adaptive, Quality, Signals, smaller_profile},
};

const SAMPLE_EVERY: Duration = Duration::from_secs(2);

/// One broadcast with a single viewer and plenty of measured upload.
struct Stream {
    pcc: Adaptive,
    nominal: Preset,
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
            pcc,
            nominal,
            now,
            viewers: 1,
        }
    }

    /// The resolution and frame rate currently being encoded.
    fn rung(&self) -> (u32, u32, u32) {
        let profile = smaller_profile(self.nominal, self.pcc.step());
        (profile.width, profile.height, profile.fps)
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
        self.pcc.adjust_pcc(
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
    assert_eq!(stream.rung(), (480, 270, 30));
    let mut waited = Duration::ZERO;
    while stream.rung() != (640, 360, 30) {
        assert!(waited < Duration::from_secs(120), "never climbed to 360p");
        stream.clean_for(SAMPLE_EVERY);
        waited += SAMPLE_EVERY;
    }

    // Queueing delay builds up for a moment (no loss), then drains.
    for rtt_ms in [400.0, 800.0, 1_400.0] {
        stream.sample(0.0, rtt_ms);
    }
    stream.clean_for(Duration::from_secs(8));

    assert_eq!(stream.rung(), (640, 360, 30));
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
fn an_encoder_stuck_between_40_and_55_fps_drops_1080p60_to_1080p30() {
    let mut stream = Stream::internet_1080p60();

    for _ in 0..6 {
        stream.encoder_at(45); // 12 s at 45/60 fps: above the 40 fps floor
    }

    assert_eq!(stream.rung(), (1920, 1080, 30));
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
fn a_rung_the_encoder_could_not_sustain_is_not_retried_within_two_minutes() {
    for max_fps in [45, 35] {
        let mut stream = Stream::internet_1080p60();
        let mut rung = stream.rung();
        for second in (2..=120).step_by(2) {
            stream.encoder_capped_at(max_fps);
            let (_, height, fps) = stream.rung();
            assert!(
                (height, fps) <= (rung.1, rung.2),
                "{max_fps} fps encoder: went back up to {height}p{fps} after {second} s"
            );
            rung = stream.rung();
        }
        assert_eq!(rung, (1920, 1080, 30), "{max_fps} fps encoder");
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

/// Highest bitrate recovery gives a rung before promoting out of it.
fn rung_ceiling_kbps((_, height, fps): (u32, u32, u32)) -> u32 {
    match (height, fps) {
        (1080, 60) => u32::MAX,
        (1080, 30) => 4_500,
        (720, 60) => 3_500,
        (720, 30) => 2_500,
        (540, 30) => 1_200,
        (360, 30) => 800,
        _ => 600,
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
    assert_eq!(stream.rung().2, 30);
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
