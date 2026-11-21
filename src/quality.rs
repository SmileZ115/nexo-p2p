use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::media::{PRESETS, Preset};

const DEFAULT_UPLOAD_KBPS: u32 = 5_500;
const AUDIO_WITH_OVERHEAD_KBPS: u32 = 160;
const MIN_VIDEO_KBPS: u32 = 420;

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewQuality {
    #[default]
    Original,
    Economy,
    Custom {
        resolution: Option<Resolution>,
        fps: Option<ViewFps>,
    },
}

impl ViewQuality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Economy => "Econômica",
            Self::Custom { .. } => "Personalizada",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ViewSource {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewFps {
    Fps10,
    Fps15,
    Fps24,
    Fps30,
}

impl ViewFps {
    pub const ALL: [Self; 4] = [Self::Fps10, Self::Fps15, Self::Fps24, Self::Fps30];

    pub fn value(self) -> u32 {
        match self {
            Self::Fps10 => 10,
            Self::Fps15 => 15,
            Self::Fps24 => 24,
            Self::Fps30 => 30,
        }
    }
}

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
            fps: self.fps.clamp(5, 60),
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
        // Leave headroom for the game and for frame conversion. Give a
        // sustainable 60 fps profile priority over more pixels at 30 fps.
        let (id, width, height, fps, kbps) = match (encoder_fps, budget) {
            (165.., 15_000..) => ("1440p60", 2560, 1440, 60, 15_000),
            // The benchmark already measures a full 1080p pipeline. About 20% of
            // headroom above the target is sufficient; requiring 85 fps made a
            // measured 73 fps machine fall back to 720p despite ample upload.
            (72.., 7_800..) => ("1080p60", 1920, 1080, 60, 10_000),
            (42.., 3_700..) => ("720p60", 1280, 720, 60, 5_200),
            (37.., 4_800..) => ("1080p30", 1920, 1080, 30, 6_500),
            (27.., 2_100..) => ("720p30", 1280, 720, 30, 3_200),
            (18.., 1_000..) => ("480p30", 854, 480, 30, 1_600),
            _ => ("360p24", 640, 360, 24, 900),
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
    scale_video: bool,
    step: usize,
    pressure_samples: u8,
    loss_samples: u8,
    stable_samples: u8,
    last_update: Instant,
}

pub struct Adaptation {
    pub kbps: u32,
    pub step: usize,
    pub reason: &'static str,
}

// Reduce detail while keeping motion smooth first. The lowest two
// profiles also reduce FPS to give a saturated encoder or link headroom.
const PROFILE_STEPS: [(u32, u32, u32); 5] = [
    (100, 60, 62),
    (75, 60, 43),
    (56, 60, 28),
    (44, 30, 17),
    (33, 24, 0),
];

pub fn smaller_profile(original: Preset, step: usize) -> Preset {
    let (size, fps, _) = PROFILE_STEPS[step];
    Preset {
        width: (original.width * size / 100 & !1).max(2),
        height: (original.height * size / 100 & !1).max(2),
        fps: original.fps.min(fps),
        ..original
    }
}

impl Adaptive {
    pub fn new(quality: Quality, initial_kbps: u32) -> Option<Self> {
        let upload_kbps = match quality {
            Quality::Auto { upload_kbps }
            | Quality::Custom {
                adaptive: true,
                upload_kbps,
                ..
            } => upload_kbps,
            _ => return None,
        };
        Some(Self {
            upload_kbps,
            target_kbps: initial_kbps,
            initial_kbps,
            scale_video: matches!(quality, Quality::Auto { .. }),
            step: 0,
            pressure_samples: 0,
            loss_samples: 0,
            stable_samples: 0,
            last_update: Instant::now(),
        })
    }

    pub fn adjust(
        &mut self,
        viewers: usize,
        total_viewers: usize,
        fraction_lost: Option<f64>,
        congested: bool,
        encoder_slow: bool,
    ) -> Option<Adaptation> {
        if self.last_update.elapsed() < Duration::from_secs(4) {
            return None;
        }
        self.last_update = Instant::now();
        let limit = self
            .initial_kbps
            .min(video_budget(self.upload_kbps, total_viewers));
        let observed_loss = viewers > 0 && fraction_lost.is_some_and(|loss| loss >= 0.025);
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
        } else if encoder_slow && !self.scale_video {
            (
                self.target_kbps * 9 / 10,
                "codificador abaixo da taxa de captura",
            )
        } else {
            let rise = (self.initial_kbps / 10).max(180);
            (self.target_kbps + rise, "recuperação da qualidade")
        };
        let target = target.max(MIN_VIDEO_KBPS).min(limit);
        let previous_step = self.step;
        if self.scale_video {
            let available = target * 100 / self.initial_kbps;
            let constrained = available < PROFILE_STEPS[self.step].2;
            if encoder_slow || constrained {
                self.stable_samples = 0;
                self.pressure_samples = self.pressure_samples.saturating_add(1);
                if self.pressure_samples >= 2 && self.step + 1 < PROFILE_STEPS.len() {
                    self.step += 1;
                    self.pressure_samples = 0;
                    reason = if encoder_slow {
                        "codificador abaixo do alvo de FPS"
                    } else {
                        "orçamento de vídeo reduzido"
                    };
                }
            } else {
                self.pressure_samples = 0;
                let can_raise = self.step > 0 && available >= PROFILE_STEPS[self.step - 1].2 + 14;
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
#[test]
fn automatic_quality_preserves_motion_during_loss_and_recovers() {
    let quality = Quality::Auto {
        upload_kbps: Some(100_000),
    };
    let original = quality.initial(95, 1);
    assert_eq!((original.width, original.fps), (1920, 60));
    assert_eq!(quality.initial(48, 1).fps, 60);
    let mut controller = Adaptive::new(quality, original.kbps).unwrap();
    for _ in 0..3 {
        controller.last_update -= Duration::from_secs(5);
        controller.adjust(1, 1, Some(0.15), false, false);
    }
    let reduced = smaller_profile(original, controller.step);
    assert!(reduced.width < original.width);
    assert_eq!(reduced.fps, original.fps);
    assert!(controller.target_kbps < original.kbps);
    for _ in 0..12 {
        controller.last_update -= Duration::from_secs(5);
        controller.adjust(1, 1, Some(0.0), false, false);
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
    let mut controller = Adaptive::new(quality, original.kbps).unwrap();
    controller.last_update -= Duration::from_secs(5);
    assert!(controller.adjust(1, 1, Some(0.30), false, false).is_none());
    assert_eq!(controller.target_kbps, original.kbps);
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

pub fn measure_upload() -> Result<u32> {
    const ENDPOINT: &str = "https://speed.cloudflare.com/__up";
    use ureq::tls::{RootCerts, TlsConfig};

    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let agent: ureq::Agent = config.into();
    let measure = |size| -> Result<f64> {
        let data = vec![0u8; size];
        let start = Instant::now();
        let mut response = agent
            .post(ENDPOINT)
            .header("Content-Type", "application/octet-stream")
            .send(data.as_slice())
            .context("O teste público de upload não respondeu.")?;
        response
            .body_mut()
            .with_config()
            .limit(4_096)
            .read_to_vec()?;
        Ok(size as f64 * 8.0 / start.elapsed().as_secs_f64().max(0.001) / 1000.0)
    };
    let _ = measure(16 * 1024)?;
    let first = measure(512 * 1024)?;
    let kbps = if first > 6000.0 {
        measure(2 * 1024 * 1024).unwrap_or(first)
    } else {
        first
    };
    Ok((kbps.round() as u32).clamp(1, 1_000_000))
}
