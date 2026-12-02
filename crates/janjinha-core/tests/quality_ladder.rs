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
        Self { pcc, nominal, now }
    }

    /// The resolution and frame rate currently being encoded.
    fn rung(&self) -> (u32, u32, u32) {
        let profile = smaller_profile(self.nominal, self.pcc.step());
        (profile.width, profile.height, profile.fps)
    }

    /// Feeds one monitor sample; the encoder keeps up with the current rung.
    fn sample(&mut self, loss: f64, rtt_ms: f64) {
        let target_fps = self.rung().2;
        self.now += SAMPLE_EVERY;
        self.pcc.adjust_pcc(
            self.now,
            Signals {
                viewers: 1,
                total_viewers: 1,
                loss_rate: Some(loss),
                rtt_ms: Some(rtt_ms),
                encoded_fps: Some(target_fps),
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
