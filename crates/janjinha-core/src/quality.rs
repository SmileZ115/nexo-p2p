use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::preset::{PRESETS, Preset};

const DEFAULT_UPLOAD_KBPS: u32 = 5_500;
const AUDIO_WITH_OVERHEAD_KBPS: u32 = 160;
const MIN_VIDEO_KBPS: u32 = 420;
const HYSTERESIS_DURATION: Duration = Duration::from_secs(10);
const RECOVERY_STEP_DURATION: Duration = Duration::from_secs(5);
const CRITICAL_FPS_DURATION: Duration = Duration::from_secs(30);
/// How long the encoder may stay below its healthy frame rate (but above the
/// floor that triggers an immediate step-down) before the ladder steps down.
const CHOKED_FPS_DURATION: Duration = HYSTERESIS_DURATION;
/// After the encoder could not sustain a rung, recovery does not promote back
/// into it for this long, so the stream does not flip 60 <-> 30 fps. The wait
/// doubles with each further failure at the same rung, up to 8x (16 min).
const ENCODER_RETRY_AFTER: Duration = Duration::from_secs(120);
const ENCODER_RETRY_MAX_DOUBLINGS: u32 = 3;
/// When raising the bitrate makes viewers lose frames again, the bitrate
/// stays at the last loss-free rate this long before the next probe, so a
/// viewer on a path that carries less than the stream does not stutter every
/// 20 s. A first loss only waits for the usual hysteresis; each further
/// failed probe doubles the wait, up to 8x (8 min).
const PROBE_RETRY_AFTER: Duration = Duration::from_secs(60);
const PROBE_RETRY_MAX_DOUBLINGS: u32 = 3;
/// Failed probes are forgotten after this long without frame loss.
const PROBE_FAILURES_FORGOTTEN_AFTER: Duration = Duration::from_secs(600);
pub const INTERNET_SLOW_START_KBPS: u32 = 4_500;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub enum Resolution {
    P360,
    P480,
    #[default]
    P720,
    P1080,
    P1440,
    P2160,
}

impl Resolution {
    pub const ALL: [Self; 6] = [
        Self::P360,
        Self::P480,
        Self::P720,
        Self::P1080,
        Self::P1440,
        Self::P2160,
    ];

    pub fn dimensions(self) -> (u32, u32) {
        match self {
            Self::P360 => (640, 360),
            Self::P480 => (854, 480),
            Self::P720 => (1280, 720),
            Self::P1080 => (1920, 1080),
            Self::P1440 => (2560, 1440),
            Self::P2160 => (3840, 2160),
        }
    }

    pub fn label(self) -> String {
        format!("{}p", self.dimensions().1)
    }
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct VideoProfile {
    pub resolution: Resolution,
    pub fps: u32,
    pub kbps: u32,
}

impl Default for VideoProfile {
    fn default() -> Self {
        Self {
            resolution: Resolution::P720,
            fps: 30,
            kbps: 3000,
        }
    }
}

impl VideoProfile {
    pub fn preset(self) -> Preset {
        let (width, height) = self.resolution.dimensions();
        Preset {
            id: "personalizado",
            width,
            height,
            fps: self.fps.clamp(30, 60),
            kbps: self.kbps.clamp(420, 30_000),
        }
    }
}

#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
pub struct Performance {
    pub upload_kbps: Option<u32>,
    pub threads: usize,
    pub encoder: String,
    pub encoder_fps: u32,
}

#[derive(Clone, Copy)]
pub enum Quality {
    Preset(Preset),
    Auto {
        upload_kbps: Option<u32>,
    },
    Custom {
        preset: Preset,
        adaptive: bool,
        upload_kbps: Option<u32>,
    },
}

impl Quality {
    pub fn select(id: &str, upload_kbps: Option<u32>) -> Result<Self> {
        if id == "auto" {
            return Ok(Self::Auto {
                upload_kbps: upload_kbps.filter(|&kbps| kbps > 0),
            });
        }
        PRESETS
            .iter()
            .find(|preset| preset.id == id)
            .copied()
            .map(Self::Preset)
            .context("Qualidade inválida.")
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Preset(preset) => preset.id,
            Self::Auto { .. } => "automática",
            Self::Custom { preset, .. } => preset.id,
        }
    }

    pub fn initial(self, encoder_fps: u32, parallel: usize) -> Preset {
        let upload = match self {
            Self::Preset(preset) | Self::Custom { preset, .. } => return preset,
            Self::Auto { upload_kbps } => upload_kbps,
        };
        let budget = video_budget(upload, parallel);
        let encoder_fps = encoder_fps / parallel.max(1) as u32;
        // Frame rate first, as in the ladder: this profile is also the highest
        // the ladder may reach, so a 30 fps start would cap the whole
        // broadcast at 30 fps. Resolution for the upload is the ladder's job.
        let (id, width, height, fps, kbps) = match (encoder_fps, budget) {
            (165.., 15_000..) => ("1440p60", 2560, 1440, 60, 15_000),
            // The benchmark already measures a full 1080p pipeline. About 20% of
            // headroom above the target is sufficient; requiring 85 fps made a
            // measured 73 fps machine fall back to 720p despite ample upload.
            (72.., 4_500..) => ("1080p60", 1920, 1080, 60, 8_000),
            // 720p60 is 45% of 1080p60's pixels, and the ladder steps down
            // to 540p60 (25%) if even that is too much.
            (18.., 1_000..) => ("720p60", 1280, 720, 60, 5_200),
            _ => ("360p30", 640, 360, 30, 900),
        };
        Preset {
            id,
            width,
            height,
            fps,
            kbps: kbps.min(budget),
        }
    }
}

pub struct Adaptive {
    pub upload_kbps: Option<u32>,
    pub target_kbps: u32,
    initial_kbps: u32,
    start_kbps: u32,
    pub network: bool,
    scale_for_network: bool,
    step: usize,
    /// Highest rung recovery may promote into (0 = the full profile).
    top_step: usize,
    recovering: bool,
    pressure_samples: u8,
    loss_samples: u8,
    stable_samples: u8,
    last_update: Instant,
    clean_since: Option<Instant>,
    critical_fps_since: Option<Instant>,
    choked_since: Option<Instant>,
    /// Rung the encoder could not sustain, and when it may be retried.
    encoder_limit: Option<EncoderLimit>,
    /// Every rung is encoded at `CAPPED_FPS`: the encoder made too few
    /// frames whatever their size.
    fps_capped: bool,
    /// Rung where 60 fps failed for want of frames, and when to retry it.
    fps_limit: Option<EncoderLimit>,
    /// Rung and encoded frame rate of the last time the encoder could not
    /// sustain 60 fps and resolution was lowered.
    last_encoder_failure: Option<(usize, u32)>,
    /// Bitrate the encoded format needs relative to H.264 (rung thresholds
    /// scale by it).
    bitrate_factor: f64,
    /// A higher bitrate made viewers lose frames: when to probe again.
    probe_backoff: Option<ProbeBackoff>,
    prev_rtt_ms: Option<f64>,
    rtt_ewma_ms: Option<f64>,
    rtt_spike_samples: u8,
    last_rtt_gradient: f64,
    prev_utility: Option<f64>,
    pcc_dir: i8,
}

/// What the broadcast observed since the previous `Adaptive::adjust_pcc` call.
#[derive(Clone, Copy, Debug, Default)]
pub struct Signals {
    /// Viewers connected or connecting to this broadcast.
    pub viewers: usize,
    /// Viewers of every broadcast on this machine (they share the upload).
    pub total_viewers: usize,
    /// Fraction of video frames (or whole MoQ groups) the worst viewer lost,
    /// if measured; see `delivery::broadcast_loss`.
    pub loss_rate: Option<f64>,
    /// Round-trip time of the viewers' paths (median), if measured.
    pub rtt_ms: Option<f64>,
    /// Most peers' send queues are saturated.
    pub congested: bool,
    /// The encoder is far below the frame-rate floor while the source delivers.
    pub below_fps_floor: bool,
    /// Frames per second delivered by the capture source, if measured.
    pub capture_fps: Option<u32>,
    /// Frames per second out of the encoder; `None` while the source is idle.
    pub encoded_fps: Option<u32>,
    /// Frame rate of the rung being encoded.
    pub target_fps: u32,
}

#[derive(Clone, Copy)]
struct ProbeBackoff {
    failures: u32,
    last_loss: Instant,
    retry_at: Instant,
    /// Viewers when the probe failed: if one leaves, its path may have been
    /// the narrow one.
    viewers: usize,
}

#[derive(Clone, Copy)]
struct EncoderLimit {
    failed_step: usize,
    failures: u32,
    retry_at: Instant,
}

pub struct Adaptation {
    pub kbps: u32,
    pub step: usize,
    pub reason: &'static str,
}

// Standard 16:9 quality ladder, frame rate first: a narrow path costs
// resolution, never 60 fps. Each rung's bitrate is what promotes into it
// (about 0.045-0.065 bits per pixel); the minimum video bitrate keeps 270p60.
// Only an encoder that cannot make 60 frames a second halves the frame rate
// (`Adaptive::encoder_gave_up`).
const PROFILE_STEPS: [(u32, u32, u32, u32); 5] = [
    (1920, 1080, 60, 4_500),
    (1280, 720, 60, 2_500),
    (960, 540, 60, 1_400),
    (640, 360, 60, 700),
    (480, 270, 60, 0),
];

/// Frame rate of every rung while the encoder cannot sustain 60 fps.
const CAPPED_FPS: u32 = 30;


pub fn smaller_profile(original: Preset, step: usize) -> Preset {
    let (w, h, fps, _) = PROFILE_STEPS[step.min(PROFILE_STEPS.len() - 1)];
    Preset {
        width: original.width.min(w),
        height: original.height.min(h),
        fps: original.fps.clamp(30, fps),
        ..original
    }
}

impl Adaptive {
    pub fn new(quality: Quality, initial_kbps: u32, now: Instant) -> Self {
        let (network, upload_kbps) = match quality {
            Quality::Auto { upload_kbps }
            | Quality::Custom {
                adaptive: true,
                upload_kbps,
                ..
            } => (true, upload_kbps),
            _ => (false, None),
        };
        Self {
            upload_kbps,
            target_kbps: initial_kbps,
            initial_kbps,
            start_kbps: initial_kbps,
            network,
            scale_for_network: matches!(quality, Quality::Auto { .. }),
            step: 0,
            top_step: 0,
            recovering: false,
            pressure_samples: 0,
            loss_samples: 0,
            stable_samples: 0,
            last_update: now,
            clean_since: None,
            critical_fps_since: None,
            choked_since: None,
            encoder_limit: None,
            fps_capped: false,
            fps_limit: None,
            last_encoder_failure: None,
            bitrate_factor: 1.0,
            probe_backoff: None,
            prev_rtt_ms: None,
            rtt_ewma_ms: None,
            rtt_spike_samples: 0,
            last_rtt_gradient: 0.0,
            prev_utility: None,
            pcc_dir: 1,
        }
    }

    /// Current rung of the quality ladder (0 = full profile); see `smaller_profile`.
    pub fn step(&self) -> usize {
        self.step
    }

    /// Whether every rung is held at 30 fps because the encoder could not
    /// make 60 frames a second whatever their size (`encoder_gave_up`).
    pub fn fps_capped(&self) -> bool {
        self.fps_capped
    }

    /// Caps the ladder at `rung` (0 = the full profile): the controller
    /// starts there and recovery never promotes above it. The low track of
    /// a simulcast broadcast stops at 540p60 this way; every other rule of
    /// the ladder (60 fps first, hysteresis, probe backoff) is unchanged.
    pub fn with_top_rung(mut self, rung: usize) -> Self {
        self.top_step = rung.min(PROFILE_STEPS.len() - 1);
        self.step = self.step.max(self.top_step);
        self
    }

    /// Starts at `kbps` instead of the full bitrate, on the highest rung
    /// (not above the top rung) that bitrate keeps, as if the bitrate had
    /// just been cut there; recovery climbs from it after the usual wait.
    pub fn starting_at(mut self, kbps: u32) -> Self {
        let kbps = kbps.clamp(MIN_VIDEO_KBPS, self.initial_kbps.max(MIN_VIDEO_KBPS));
        self.target_kbps = kbps;
        self.start_kbps = kbps;
        self.step = self.top_step;
        while self.scale_for_network
            && self.step + 1 < PROFILE_STEPS.len()
            && !self.keeps_rung(kbps, self.step)
        {
            self.step += 1;
        }
        self
    }

    /// The broadcast now encodes `format`: a more efficient one reaches
    /// each rung at a lower bitrate.
    pub fn set_format(&mut self, format: crate::codec::VideoFormat) {
        self.bitrate_factor = format.bitrate_factor();
    }

    /// Bitrate that promotes into `step` in the current format.
    fn threshold(&self, step: usize) -> u32 {
        (f64::from(PROFILE_STEPS[step].3) * self.bitrate_factor).round() as u32
    }

    /// A rung is kept until the bitrate falls below 3/4 of the bitrate that
    /// promotes into it. One 24% congestion cut (PCC's mildest) therefore
    /// never changes resolution or frame rate by itself, and a rung that
    /// was just promoted at its threshold does not bounce straight back down.
    fn keeps_rung(&self, target_kbps: u32, step: usize) -> bool {
        u64::from(target_kbps) * 4 >= u64::from(self.threshold(step)) * 3
    }

    /// Resolution and frame rate to encode, `original` scaled down to the
    /// current rung.
    pub fn profile(&self, original: Preset) -> Preset {
        let mut profile = smaller_profile(original, self.step);
        if self.fps_capped {
            profile.fps = profile.fps.min(CAPPED_FPS);
        }
        profile
    }

    /// Whether the encoder falling behind still leaves something to lower.
    fn encoder_can_step_down(&self) -> bool {
        !self.fps_capped || self.step + 1 < PROFILE_STEPS.len()
    }

    /// The encoder could not sustain the current rung, making `encoded_fps`.
    /// At 60 fps a smaller resolution is tried first, since it keeps the
    /// frame rate. If the encoder then makes about as many frames as one
    /// rung up, its limit is per frame (a game holding the GPU), not per
    /// pixel: it gets the larger resolution back at 30 fps instead. At
    /// 30 fps, only resolution is left to lower.
    fn encoder_gave_up(&mut self, encoded_fps: Option<u32>, now: Instant) {
        let step = self.step;
        if self.fps_capped {
            self.step += 1;
            self.encoder_failed_at(step, now);
            return;
        }
        let encoded = encoded_fps.unwrap_or(0);
        let smaller_did_not_help = self
            .last_encoder_failure
            .is_some_and(|(failed_step, failed_fps)| {
                failed_step + 1 == step && encoded * 2 < failed_fps * 3
            });
        let failed_here_before = self.fps_limit.is_some_and(|limit| limit.failed_step == step);
        if smaller_did_not_help || failed_here_before || step + 1 == PROFILE_STEPS.len() {
            if smaller_did_not_help {
                self.step = step - 1;
                self.encoder_limit = None;
            }
            self.fps_capped = true;
            self.last_encoder_failure = None;
            let failures = match self.fps_limit {
                Some(limit) if limit.failed_step == self.step => limit.failures + 1,
                _ => 1,
            };
            let doublings = (failures - 1).min(ENCODER_RETRY_MAX_DOUBLINGS);
            self.fps_limit = Some(EncoderLimit {
                failed_step: self.step,
                failures,
                retry_at: now + ENCODER_RETRY_AFTER * (1 << doublings),
            });
        } else {
            self.last_encoder_failure = Some((step, encoded));
            self.step += 1;
            self.encoder_failed_at(step, now);
        }
    }

    /// Whether recovery may try 60 fps again.
    fn may_lift_fps_cap(&self, now: Instant) -> bool {
        self.fps_capped && self.fps_limit.is_none_or(|limit| now >= limit.retry_at)
    }

    /// Whether recovery may promote to the next rung up (`step - 1`).
    fn may_promote(&self, now: Instant) -> bool {
        self.encoder_limit
            .is_none_or(|limit| self.step - 1 > limit.failed_step || now >= limit.retry_at)
    }

    /// Records that the encoder could not sustain `failed_step`.
    fn encoder_failed_at(&mut self, failed_step: usize, now: Instant) {
        let failures = match self.encoder_limit {
            Some(limit) if limit.failed_step == failed_step => limit.failures + 1,
            _ => 1,
        };
        let doublings = (failures - 1).min(ENCODER_RETRY_MAX_DOUBLINGS);
        self.encoder_limit = Some(EncoderLimit {
            failed_step,
            failures,
            retry_at: now + ENCODER_RETRY_AFTER * (1 << doublings),
        });
    }

    /// Records that viewers lost frames. A loss right after the bitrate was
    /// raised is a failed probe and doubles the wait; further losses while
    /// cutting only restart it.
    fn frames_lost(&mut self, probing: bool, viewers: usize, now: Instant) {
        let failures = match self.probe_backoff {
            Some(backoff)
                if now.saturating_duration_since(backoff.last_loss)
                    >= PROBE_FAILURES_FORGOTTEN_AFTER =>
            {
                1
            }
            Some(backoff) if probing => backoff.failures + 1,
            Some(backoff) => backoff.failures,
            None => 1,
        };
        let wait = match failures {
            1 => Duration::ZERO,
            _ => PROBE_RETRY_AFTER * (1 << (failures - 2).min(PROBE_RETRY_MAX_DOUBLINGS)),
        };
        self.probe_backoff = Some(ProbeBackoff {
            failures,
            last_loss: now,
            retry_at: now + wait,
            viewers,
        });
    }

    /// Whether a recent loss still keeps the bitrate from being raised.
    fn probe_held(&mut self, viewers: usize, now: Instant) -> bool {
        if self
            .probe_backoff
            .is_some_and(|backoff| viewers < backoff.viewers)
        {
            self.probe_backoff = None;
        }
        self.probe_backoff
            .is_some_and(|backoff| now < backoff.retry_at)
    }

    pub fn last_rtt_gradient(&self) -> f64 {
        self.last_rtt_gradient
    }

    pub fn enable_internet_slow_start(&mut self) -> u32 {
        if self.network && self.initial_kbps > INTERNET_SLOW_START_KBPS {
            self.start_kbps = INTERNET_SLOW_START_KBPS;
            self.target_kbps = INTERNET_SLOW_START_KBPS;
            self.recovering = true;
        }
        self.target_kbps
    }

    /// PCC (Performance-oriented Congestion Control) utility-based rate controller.
    /// Evaluates delivery rate vs RTT gradient and MoQ group loss/reset rate,
    /// enforcing 10s hysteresis, stepped recovery (Bitrate -> FPS -> Resolution),
    /// and a CPU safety lock when `encoded_fps < target_fps`.
    pub fn adjust_pcc(&mut self, now: Instant, signals: Signals) -> Option<Adaptation> {
        let Signals {
            viewers,
            total_viewers,
            loss_rate,
            rtt_ms,
            congested,
            below_fps_floor,
            capture_fps,
            encoded_fps,
            target_fps,
        } = signals;
        let elapsed = now.saturating_duration_since(self.last_update);
        if elapsed < Duration::from_secs(2) {
            return None;
        }
        let dt = elapsed.as_secs_f64().max(0.5);
        self.last_update = now;
        let limit = if self.network {
            self.initial_kbps
                .min(video_budget(self.upload_kbps, total_viewers))
        } else {
            self.initial_kbps
        };
        let loss = loss_rate.unwrap_or(0.0).clamp(0.0, 1.0);
        let zero_loss = loss_rate.is_some_and(|l| l <= 0.0);
        let fps_tolerance = (target_fps / 15).max(2);
        let healthy_fps_floor = target_fps.saturating_sub(fps_tolerance);
        let encoder_choked =
            below_fps_floor || encoded_fps.is_some_and(|fps| fps < healthy_fps_floor);
        let encoder_healthy =
            !below_fps_floor && encoded_fps.is_some_and(|fps| fps >= healthy_fps_floor);

        let prev_rtt = self.rtt_ewma_ms;
        let smoothed_rtt = match (rtt_ms, prev_rtt) {
            (Some(cur), Some(prev)) => Some(prev * 0.65 + cur * 0.35),
            (Some(cur), None) => Some(cur),
            (None, prev) => prev,
        };
        self.rtt_ewma_ms = smoothed_rtt;
        let rtt_gradient = match (smoothed_rtt, prev_rtt) {
            (Some(cur), Some(prev)) => ((cur - prev) / dt / 100.0).clamp(-1.0, 1.0),
            _ => 0.0,
        };
        if let Some(cur) = rtt_ms {
            self.prev_rtt_ms = Some(cur);
        }
        self.last_rtt_gradient = rtt_gradient;

        let r = f64::from(self.target_kbps);
        let utility = r * (1.0 - 10.0 * loss.min(0.5)) - 4.0 * r * rtt_gradient.max(0.0);
        let _ = self.prev_utility.replace(utility);

        let congested = self.network && congested;
        let rtt_rising = rtt_gradient > 0.50 && smoothed_rtt.is_some_and(|rtt| rtt >= 200.0);
        self.rtt_spike_samples = if rtt_rising {
            self.rtt_spike_samples.saturating_add(1)
        } else {
            0
        };
        let sustained_rtt_spike = self.rtt_spike_samples >= 2;
        let previous_step = self.step;
        let previous_capped = self.fps_capped;
        let mut stepped_up = false;
        let mut reason = "PCC · estabilidade";

        let target_raw = if self.target_kbps > limit {
            self.clean_since = None;
            self.recovering = false;
            reason = "orçamento de upload por espectador";
            limit
        } else if !self.network {
            if encoder_choked {
                self.clean_since = None;
                self.recovering = false;
                reason = "PCC · encoder saturado";
            } else if encoder_healthy && self.may_lift_fps_cap(now) {
                let clean_elapsed = now.saturating_duration_since(*self.clean_since.get_or_insert(now));
                if clean_elapsed >= HYSTERESIS_DURATION {
                    self.fps_capped = false;
                    stepped_up = true;
                    self.clean_since = Some(now);
                    reason = "PCC · recuperação em degrau (FPS)";
                }
            } else if self.step > self.top_step && encoder_healthy && self.may_promote(now) {
                let wait = if self.recovering {
                    RECOVERY_STEP_DURATION
                } else {
                    HYSTERESIS_DURATION
                };
                let clean_elapsed = now.saturating_duration_since(*self.clean_since.get_or_insert(now));
                if clean_elapsed >= wait {
                    self.step -= 1;
                    stepped_up = true;
                    self.recovering = true;
                    self.clean_since = Some(now);
                    let (prev_w, prev_h, _, _) = PROFILE_STEPS[previous_step];
                    let (new_w, new_h, _, _) = PROFILE_STEPS[self.step];
                    reason = if new_w > prev_w || new_h > prev_h {
                        "PCC · recuperação em degrau (resolução)"
                    } else {
                        "PCC · recuperação em degrau (FPS)"
                    };
                }
            } else {
                self.clean_since = None;
            }
            self.initial_kbps
        } else if viewers == 0 {
            self.clean_since = None;
            self.recovering = self.start_kbps < self.initial_kbps;
            self.start_kbps
        } else if congested || loss >= 0.04 || sustained_rtt_spike {
            // Checked before the CPU lock: viewers losing frames need a lower
            // bitrate whatever the encoder is doing, or a relayed viewer stays
            // at 5-8 fps for as long as a game keeps the encoder busy.
            if loss >= 0.04 {
                self.frames_lost(self.recovering, viewers, now);
            }
            self.clean_since = None;
            self.recovering = false;
            self.stable_samples = 0;
            self.pcc_dir = -1;
            reason = if congested {
                "PCC · fila MoQ saturada"
            } else if loss >= 0.04 {
                "PCC · descarte de grupos MoQ"
            } else {
                "PCC · gradiente de RTT elevado"
            };
            let cut = if loss >= 0.12 { 62 } else { 76 };
            self.target_kbps * cut / 100
        } else if encoder_choked {
            // CPU safety lock: freeze bitrate (neither increase nor decrease) while encoder is choked.
            self.clean_since = None;
            self.recovering = false;
            self.stable_samples = 0;
            self.pcc_dir = -1;
            reason = "PCC · encoder saturado";
            self.target_kbps
        } else if !zero_loss || !encoder_healthy || smoothed_rtt.is_some_and(|rtt| rtt >= 500.0) {
            self.clean_since = None;
            self.recovering = false;
            self.stable_samples = 0;
            self.target_kbps
        } else {
            // Clean network (loss == 0%) and healthy encoder (encoded_fps >= target_fps).
            // Enforce 10s hysteresis after a drop, then 5s per consecutive step: Bitrate -> FPS -> Resolution.
            let wait = if self.recovering {
                RECOVERY_STEP_DURATION
            } else {
                HYSTERESIS_DURATION
            };
            let clean_elapsed = now.saturating_duration_since(*self.clean_since.get_or_insert(now));
            if clean_elapsed >= wait {
                let step_ceiling = if self.scale_for_network && self.step > self.top_step {
                    self.threshold(self.step - 1).min(limit)
                } else {
                    limit
                };
                if self.may_lift_fps_cap(now) {
                    self.fps_capped = false;
                    stepped_up = true;
                    self.recovering = true;
                    self.clean_since = Some(now);
                    reason = "PCC · recuperação em degrau (FPS)";
                    self.target_kbps
                } else if self.target_kbps < step_ceiling && self.probe_held(viewers, now) {
                    self.target_kbps
                } else if self.target_kbps < step_ceiling {
                    self.pcc_dir = 1;
                    self.recovering = true;
                    let increment = (self.target_kbps / 4).clamp(200, 500);
                    self.clean_since = Some(now);
                    reason = "PCC · recuperação em degrau (bitrate)";
                    (self.target_kbps + increment).min(step_ceiling)
                } else if self.step > self.top_step
                    && (!self.scale_for_network || self.target_kbps >= self.threshold(self.step - 1))
                    && self.may_promote(now)
                {
                    self.pcc_dir = 1;
                    self.step -= 1;
                    stepped_up = true;
                    self.recovering = true;
                    self.clean_since = Some(now);
                    let (prev_w, prev_h, _, _) = PROFILE_STEPS[previous_step];
                    let (new_w, new_h, _, _) = PROFILE_STEPS[self.step];
                    reason = if new_w > prev_w || new_h > prev_h {
                        "PCC · recuperação em degrau (resolução)"
                    } else {
                        "PCC · recuperação em degrau (FPS)"
                    };
                    self.target_kbps
                } else {
                    self.target_kbps
                }
            } else {
                self.target_kbps
            }
        };

        let target = target_raw.max(MIN_VIDEO_KBPS).min(limit);
        let constrained = self.scale_for_network && !self.keeps_rung(target, self.step);
        let critical_fps = encoded_fps.is_some_and(|fps| fps < target_fps / 2);
        let critical_cpu_step_down = if critical_fps {
            now.saturating_duration_since(*self.critical_fps_since.get_or_insert(now))
                >= CRITICAL_FPS_DURATION
        } else {
            self.critical_fps_since = None;
            false
        };
        // Only frames lost between the source and the encoder count: a source
        // that simply delivers fewer frames (a 45 fps game, a mostly static
        // Wayland window) is no reason to lower the frame rate.
        let source_fps = capture_fps.map_or(target_fps, |fps| fps.min(target_fps));
        let encoder_behind = encoded_fps.is_some_and(|fps| fps + fps_tolerance < source_fps);
        let sustained_choke = if encoder_behind {
            now.saturating_duration_since(*self.choked_since.get_or_insert(now))
                >= CHOKED_FPS_DURATION
        } else {
            self.choked_since = None;
            false
        };
        if !stepped_up && critical_cpu_step_down && self.encoder_can_step_down() {
            self.encoder_gave_up(encoded_fps, now);
            self.critical_fps_since = Some(now);
            self.pressure_samples = 0;
            self.clean_since = None;
            self.recovering = false;
            reason = "saturação crítica de CPU · resolução reduzida";
        } else if !stepped_up && sustained_choke && self.encoder_can_step_down() {
            // Between the floor and the target (e.g. 40-55 fps of 60) the CPU
            // lock only froze the bitrate, so the stream stayed stuck forever.
            self.encoder_gave_up(encoded_fps, now);
            self.choked_since = Some(now);
            self.pressure_samples = 0;
            self.clean_since = None;
            self.recovering = false;
            reason = "encoder abaixo do alvo de FPS · perfil reduzido";
        } else if !stepped_up && (below_fps_floor || constrained) {
            self.clean_since = None;
            self.recovering = false;
            self.pressure_samples = self.pressure_samples.saturating_add(1);
            if self.pressure_samples >= 2 {
                if below_fps_floor && self.encoder_can_step_down() {
                    self.encoder_gave_up(encoded_fps, now);
                    self.pressure_samples = 0;
                    reason = "FPS abaixo do mínimo · resolução reduzida";
                } else if !below_fps_floor && self.step + 1 < PROFILE_STEPS.len() {
                    self.step += 1;
                    self.pressure_samples = 0;
                    reason = "orçamento de vídeo reduzido";
                }
            }
        } else if !stepped_up {
            self.pressure_samples = 0;
        }
        // A smaller rung gets no more bitrate than recovery would give it:
        // 270p at 6 Mb/s made every frame as large as at 1080p and kept a
        // relayed viewer at 8 fps after the encoder forced the step down.
        let target = if self.scale_for_network && self.step > previous_step {
            target.min(self.threshold(self.step - 1)).max(MIN_VIDEO_KBPS)
        } else {
            target
        };
        if target == self.target_kbps
            && self.step == previous_step
            && self.fps_capped == previous_capped
        {
            return None;
        }
        self.target_kbps = target;
        Some(Adaptation {
            kbps: target,
            step: self.step,
            reason,
        })
    }

    pub fn adjust(
        &mut self,
        now: Instant,
        viewers: usize,
        total_viewers: usize,
        fraction_lost: Option<f64>,
        congested: bool,
        below_fps_floor: bool,
    ) -> Option<Adaptation> {
        if now.saturating_duration_since(self.last_update) < Duration::from_secs(4) {
            return None;
        }
        self.last_update = now;
        let limit = if self.network {
            self.initial_kbps
                .min(video_budget(self.upload_kbps, total_viewers))
        } else {
            self.initial_kbps
        };
        let congested = self.network && congested;
        let observed_loss =
            self.network && viewers > 0 && fraction_lost.is_some_and(|loss| loss >= 0.025);
        self.loss_samples = if observed_loss {
            self.loss_samples.saturating_add(1)
        } else {
            0
        };
        // One late or reordered RTCP report must not visibly degrade a movie.
        // Confirm loss in two consecutive sampling intervals before reacting.
        let losing_packets = self.loss_samples >= 2;
        let (target, mut reason) = if self.target_kbps > limit {
            (limit, "orçamento de upload por espectador")
        } else if losing_packets || congested {
            let retained = if fraction_lost.is_some_and(|loss| loss >= 0.08) {
                60
            } else {
                78
            };
            let reason = if losing_packets {
                "perda de pacotes"
            } else {
                "fila de envio saturada"
            };
            (self.target_kbps * retained / 100, reason)
        } else if observed_loss {
            (self.target_kbps, "confirmando perda de pacotes")
        } else {
            let rise = (self.initial_kbps / 10).max(180);
            (self.target_kbps + rise, "recuperação da qualidade")
        };
        let target = target.max(MIN_VIDEO_KBPS).min(limit);
        let previous_step = self.step;
        let constrained = self.scale_for_network && target < self.threshold(self.step);
        if below_fps_floor || constrained {
            self.stable_samples = 0;
            self.pressure_samples = self.pressure_samples.saturating_add(1);
            if self.pressure_samples >= 2 && self.step + 1 < PROFILE_STEPS.len() {
                self.step += 1;
                self.pressure_samples = 0;
                reason = if below_fps_floor {
                    "FPS abaixo de 30 · resolução reduzida"
                } else {
                    "orçamento de vídeo reduzido"
                };
            }
        } else {
            self.pressure_samples = 0;
            let can_raise = self.step > self.top_step
                && (!self.scale_for_network || target >= self.threshold(self.step - 1));
            if can_raise && !losing_packets && !congested {
                self.stable_samples += 1;
                if self.stable_samples >= 4 {
                    self.step -= 1;
                    self.stable_samples = 0;
                    reason = "recuperação do perfil de vídeo";
                }
            } else {
                self.stable_samples = 0;
            }
        }
        if target == self.target_kbps && self.step == previous_step {
            return None;
        }
        self.target_kbps = target;
        Some(Adaptation {
            kbps: target,
            step: self.step,
            reason,
        })
    }
}

fn video_budget(upload: Option<u32>, viewers: usize) -> u32 {
    let upload = u64::from(upload.unwrap_or(DEFAULT_UPLOAD_KBPS));
    (upload * 75 / 100 / viewers.max(1) as u64)
        .saturating_sub(u64::from(AUDIO_WITH_OVERHEAD_KBPS))
        .max(u64::from(MIN_VIDEO_KBPS)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_quality_preserves_frame_rate_first_during_loss_and_recovers() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let original = quality.initial(95, 1);
        assert_eq!((original.width, original.fps), (1920, 60));
        assert_eq!(
            (quality.initial(48, 1).width, quality.initial(48, 1).fps),
            (1280, 60)
        );
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        for _ in 0..4 {
            controller.last_update -= Duration::from_secs(5);
            controller.adjust(Instant::now(), 1, 1, Some(0.15), false, false);
        }
        let reduced = smaller_profile(original, controller.step);
        assert_eq!((reduced.width, reduced.fps), (1280, 60));
        assert!(controller.target_kbps < original.kbps);
        for _ in 0..12 {
            controller.last_update -= Duration::from_secs(5);
            controller.adjust(Instant::now(), 1, 1, Some(0.0), false, false);
        }
        assert_eq!(controller.step, 0);
        assert_eq!(controller.target_kbps, original.kbps);
    }

    #[test]
    fn automatic_quality_ignores_one_transient_loss_report() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let original = quality.initial(95, 1);
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        controller.last_update -= Duration::from_secs(5);
        assert!(controller.adjust(Instant::now(), 1, 1, Some(0.30), false, false).is_none());
        assert_eq!(controller.target_kbps, original.kbps);
    }

    #[test]
    fn sustained_low_fps_reduces_resolution_even_for_a_manual_profile() {
        let preset = PRESETS[1];
        let mut controller = Adaptive::new(Quality::Preset(preset), preset.kbps, Instant::now());
        assert!(!controller.network);
        controller.last_update -= Duration::from_secs(5);
        assert!(controller.adjust(Instant::now(), 0, 0, None, false, true).is_none());
        controller.last_update -= Duration::from_secs(5);
        let change = controller.adjust(Instant::now(), 0, 0, None, false, true).unwrap();
        let reduced = smaller_profile(preset, change.step);
        assert!(reduced.width < preset.width);
        assert_eq!(reduced.fps, 30);
        assert_eq!(change.kbps, preset.kbps);
        for _ in 0..8 {
            controller.last_update -= Duration::from_secs(5);
            controller.adjust(Instant::now(), 0, 0, None, false, false);
        }
        assert_eq!(controller.step, 0);
    }

    #[test]
    fn automatic_quality_uses_1080p60_with_measured_headroom() {
        let quality = Quality::Auto {
            upload_kbps: Some(84_660),
        };
        let profile = quality.initial(73, 1);
        assert_eq!(profile.id, "1080p60");
        assert_eq!(
            (profile.width, profile.height, profile.fps),
            (1920, 1080, 60)
        );
    }
}

#[cfg(test)]
mod pcc_tests {
    use super::*;

    /// Positional shorthand used by the original PCC tests.
    #[allow(clippy::too_many_arguments)]
    fn signals(
        viewers: usize,
        total_viewers: usize,
        loss_rate: Option<f64>,
        rtt_ms: Option<f64>,
        congested: bool,
        below_fps_floor: bool,
        encoded_fps: Option<u32>,
        target_fps: u32,
    ) -> Signals {
        Signals {
            viewers,
            total_viewers,
            loss_rate,
            rtt_ms,
            congested,
            below_fps_floor,
            capture_fps: None,
            encoded_fps,
            target_fps,
        }
    }

    #[test]
    fn pcc_waits_10s_hysteresis_with_zero_loss_before_stepping_up() {
        let quality = Quality::Auto {
            upload_kbps: Some(50_000),
        };
        let original = PRESETS[0]; // 1080p60 @ 8000 kb/s
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        for _ in 0..6 {
            controller.last_update -= Duration::from_secs(3);
            controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.15), Some(140.0), false, false, Some(60), 60));
        }
        let low = controller.target_kbps;
        assert!(low < 4_000);

        // Let step settle if constrained, then verify clean network for < 10s holds bitrate.
        controller.step = PROFILE_STEPS.len() - 1; // 270p60 (floor 0 kb/s)
        controller.pressure_samples = 0;
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_none()
        );
        assert!(controller.clean_since.is_some());

        // Any non-zero loss (e.g. 0.5%) resets the 10s hysteresis window.
        controller.clean_since = Some(Instant::now() - Duration::from_secs(9));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.005), Some(40.0), false, false, Some(30), 30))
                .is_none()
        );
        assert!(controller.clean_since.is_none());

        // After >= 10s with loss == 0% and healthy encoder, climb 1 single step (not 2x).
        controller.clean_since = Some(Instant::now() - Duration::from_secs(11));
        controller.last_update -= Duration::from_secs(3);
        let recovery = controller
            .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
            .expect("expected single-step bitrate recovery");
        let expected_inc = (low / 4).clamp(200, 500);
        assert_eq!(recovery.kbps, (low + expected_inc).min(PROFILE_STEPS[3].3));
        assert_eq!(recovery.reason, "PCC · recuperação em degrau (bitrate)");

        // Next sample 2s later must wait another 10s.
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_none()
        );
    }

    #[test]
    fn pcc_recovers_in_steps_bitrate_then_resolution() {
        let quality = Quality::Auto {
            upload_kbps: Some(50_000),
        };
        let original = PRESETS[0]; // 1080p60 @ 8000 kb/s
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        controller.step = 3; // 640x360@60 (ceiling for step 2 = 1400 kb/s)
        controller.target_kbps = 800;
        let mut clean_sample = || {
            controller.clean_since = Some(Instant::now() - Duration::from_secs(11));
            controller.last_update -= Duration::from_secs(3);
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(60), 60))
                .unwrap()
        };

        // Bitrate first, one increment per clean window, up to 540p60's threshold.
        let r1 = clean_sample();
        assert_eq!((r1.kbps, r1.step), (1000, 3));
        assert_eq!(r1.reason, "PCC · recuperação em degrau (bitrate)");
        let r2 = clean_sample();
        assert_eq!((r2.kbps, r2.step), (1250, 3));
        let r3 = clean_sample();
        assert_eq!((r3.kbps, r3.step), (1400, 3));

        // At the ceiling, resolution is promoted: 360p60 -> 540p60 (step 3 -> 2).
        let r4 = clean_sample();
        assert_eq!((r4.kbps, r4.step), (1400, 2));
        assert_eq!(r4.reason, "PCC · recuperação em degrau (resolução)");

        // Verify all ladder steps are standard 16:9 resolutions and >= 30 fps.
        let allowed = [
            (1920, 1080),
            (1280, 720),
            (960, 540),
            (640, 360),
            (480, 270),
        ];
        for step in 0..PROFILE_STEPS.len() {
            let p = smaller_profile(original, step);
            assert!(
                allowed.contains(&(p.width, p.height)),
                "unexpected non-standard resolution {}x{}",
                p.width,
                p.height
            );
            assert!(p.fps >= 30, "fps dropped below 30: {}", p.fps);
        }
    }

    #[test]
    fn pcc_freezes_bitrate_when_encoder_is_choked() {
        let quality = Quality::Auto {
            upload_kbps: Some(50_000),
        };
        let original = PRESETS[0]; // 1080p60 @ 8000 kb/s
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        for _ in 0..4 {
            controller.last_update -= Duration::from_secs(3);
            controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.15), Some(140.0), false, false, Some(60), 60));
        }
        let low = controller.target_kbps;
        assert!(low < original.kbps);

        // Clean network for > 10s, but encoder is choked (55/60 fps, even with below_fps_floor = false).
        controller.clean_since = Some(Instant::now() - Duration::from_secs(11));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(55), 60))
                .is_none()
        );
        assert_eq!(controller.target_kbps, low);
        assert!(controller.clean_since.is_none());

        // Network loss still cuts the bitrate while the encoder is choked:
        // viewers losing frames would otherwise stay at a few fps.
        controller.last_update -= Duration::from_secs(3);
        let _ = controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.20), Some(140.0), true, false, Some(25), 30));
        let cut = controller.target_kbps;
        assert!(cut < low);

        // Once encoder recovers, recovery must still wait 10s.
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(60), 60))
                .is_none()
        );
        assert_eq!(controller.target_kbps, cut);
    }

    #[test]
    fn pcc_recovers_to_at_least_540p60_with_minor_fps_jitter() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let original = PRESETS[0]; // 1080p60 @ 8000 kb/s
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        // Drop all the way to 270p60 (last rung, 420 kb/s) under severe congestion.
        for _ in 0..16 {
            controller.last_update -= Duration::from_secs(3);
            controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.5), Some(500.0), true, false, Some(30), 30));
        }
        assert_eq!(controller.step, PROFILE_STEPS.len() - 1);
        assert_eq!(controller.target_kbps, 420);

        // Network clears; encoder reports 29/30 fps (normal 1-frame rounding jitter).
        for _ in 0..12 {
            controller.clean_since = Some(Instant::now() - Duration::from_secs(11));
            controller.last_update -= Duration::from_secs(3);
            controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(80.0), false, false, Some(29), 30));
        }
        assert!(
            controller.step <= 2,
            "expected recovery to at least 540p60 (step <= 2), got step {}",
            controller.step
        );
        assert!(
            controller.target_kbps >= 1_400,
            "expected bitrate >= 1400 kb/s, got {}",
            controller.target_kbps
        );
    }



    #[test]
    fn pcc_forces_step_down_after_30s_critical_fps_even_with_frozen_bitrate() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let original = PRESETS[0]; // 1080p60
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        controller.critical_fps_since = Some(Instant::now() - Duration::from_secs(31));
        controller.last_update -= Duration::from_secs(3);
        let change = controller
            .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(20), 60))
            .unwrap();
        assert_eq!(change.step, 1);
        assert_eq!(change.kbps, original.kbps);
        assert_eq!(change.reason, "saturação crítica de CPU · resolução reduzida");
    }

    #[test]
    fn pcc_uses_10s_after_drop_then_5s_for_consecutive_recovery_steps() {
        let quality = Quality::Auto {
            upload_kbps: Some(50_000),
        };
        let original = PRESETS[0];
        let mut controller = Adaptive::new(quality, original.kbps, Instant::now());
        for _ in 0..4 {
            controller.last_update -= Duration::from_secs(3);
            controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.15), Some(140.0), false, false, Some(60), 60));
        }
        controller.step = PROFILE_STEPS.len() - 1;
        controller.pressure_samples = 0;

        // First recovery step requires full 10s hysteresis (6s is not enough).
        controller.clean_since = Some(Instant::now() - Duration::from_secs(6));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_none()
        );

        controller.clean_since = Some(Instant::now() - Duration::from_secs(11));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_some()
        );

        // Consecutive clean recovery step only needs 5s.
        controller.clean_since = Some(Instant::now() - Duration::from_secs(6));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_some()
        );

        // Any loss resets back to 10s hysteresis.
        controller.last_update -= Duration::from_secs(3);
        let _ = controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.01), Some(40.0), false, false, Some(30), 30));
        controller.clean_since = Some(Instant::now() - Duration::from_secs(6));
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(40.0), false, false, Some(30), 30))
                .is_none()
        );
    }

    #[test]
    fn pcc_internet_slow_start_caps_initial_target_and_ramps_up() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let mut controller = Adaptive::new(quality, 8_000, Instant::now());
        assert_eq!(controller.enable_internet_slow_start(), INTERNET_SLOW_START_KBPS);
        assert_eq!(controller.target_kbps, INTERNET_SLOW_START_KBPS);

        // With 0 viewers, target stays at slow-start ceiling.
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(0, 0, None, None, false, false, Some(60), 60))
                .is_none()
        );
        assert_eq!(controller.target_kbps, INTERNET_SLOW_START_KBPS);

        // With clean network and 5s elapsed, ramps up toward initial_kbps.
        controller.clean_since = Some(Instant::now() - Duration::from_secs(6));
        controller.last_update -= Duration::from_secs(3);
        let change = controller
            .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(60.0), false, false, Some(60), 60))
            .unwrap();
        assert_eq!(change.kbps, 5_000);
    }

    #[test]
    fn pcc_ignores_single_rtt_jitter_spike_without_loss() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let mut controller = Adaptive::new(quality, 4_500, Instant::now());
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(140.0), false, false, Some(60), 60))
                .is_none()
        );
        // Single transient RTT spike (140 -> 600 ms) with 0% loss must not cut bitrate.
        controller.last_update -= Duration::from_secs(3);
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(600.0), false, false, Some(60), 60))
                .is_none()
        );
        assert_eq!(controller.target_kbps, 4_500);
    }

    #[test]
    fn pcc_reacts_to_sustained_rtt_inflation() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let mut controller = Adaptive::new(quality, 4_500, Instant::now());
        controller.last_update -= Duration::from_secs(3);
        let _ = controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(150.0), false, false, Some(60), 60));
        controller.last_update -= Duration::from_secs(3);
        let _ = controller.adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(700.0), false, false, Some(60), 60));
        controller.last_update -= Duration::from_secs(3);
        let change = controller
            .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(1_400.0), false, false, Some(60), 60))
            .unwrap();
        assert_eq!(change.reason, "PCC · gradiente de RTT elevado");
        assert!(change.kbps < 4_500);
    }

    #[test]
    fn pcc_does_not_trigger_critical_cpu_when_source_is_idle() {
        let quality = Quality::Auto {
            upload_kbps: Some(100_000),
        };
        let mut controller = Adaptive::new(quality, 4_500, Instant::now());
        controller.critical_fps_since = Some(Instant::now() - Duration::from_secs(31));
        controller.last_update -= Duration::from_secs(3);
        // When source is idle (Wayland static screen), monitor passes encoded_fps = None.
        assert!(
            controller
                .adjust_pcc(Instant::now(), signals(1, 1, Some(0.0), Some(140.0), false, false, None, 60))
                .is_none()
        );
        assert_eq!(controller.step, 0);
        assert!(controller.critical_fps_since.is_none());
    }
}
