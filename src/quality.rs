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
    pub fn from_preset(preset: Preset) -> Self {
        let resolution = Resolution::ALL
            .into_iter()
            .find(|resolution| {
                let (width, height) = resolution.dimensions();
                width >= preset.width && height >= preset.height
            })
            .unwrap_or(Resolution::P2160);
        Self {
            resolution,
            fps: preset.fps,
            kbps: preset.kbps,
        }
    }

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

impl Performance {
    pub fn recommended(&self) -> VideoProfile {
        use Resolution::*;
        let budget = video_budget(self.upload_kbps, 1);
        let (resolution, fps, kbps) = match (self.encoder_fps, budget) {
            (90.., 9000..) => (P1080, 60, 8000),
            (43.., 4800..) => (P1080, 30, 5000),
            (28.., 2100..) => (P720, 30, 3000),
            (14.., 1000..) => (P480, 30, 1450),
            _ => (P360, 24, 900),
        };
        VideoProfile {
            resolution,
            fps,
            kbps: kbps.min(budget),
        }
    }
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

    pub fn initial(self, gpu: bool, threads: usize) -> Preset {
        let upload_kbps = match self {
            Self::Preset(preset) => return preset,
            Self::Auto { upload_kbps } => upload_kbps,
            Self::Custom { preset, .. } => return preset,
        };
        let budget = video_budget(upload_kbps, 1);
        let mut preset = if gpu && budget >= 9_000 {
            PRESETS[2]
        } else if (gpu || threads >= 4) && budget >= 4_600 {
            PRESETS[1]
        } else if (gpu || threads >= 3) && budget >= 1_700 {
            PRESETS[0]
        } else {
            Preset {
                id: "480p30",
                width: 854,
                height: 480,
                fps: 30,
                kbps: 1_450,
            }
        };
        preset.kbps = preset.kbps.min(budget);
        preset
    }
}

pub struct Adaptive {
    pub upload_kbps: Option<u32>,
    pub target_kbps: u32,
    initial_kbps: u32,
    last_update: Instant,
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
            last_update: Instant::now(),
        })
    }

    pub fn adjust(
        &mut self,
        viewers: usize,
        total_viewers: usize,
        fraction_lost: Option<f64>,
        encoder_slow: bool,
    ) -> Option<(u32, &'static str)> {
        if self.last_update.elapsed() < Duration::from_secs(4) {
            return None;
        }
        self.last_update = Instant::now();
        let limit = self
            .initial_kbps
            .min(video_budget(self.upload_kbps, total_viewers));
        let (target, reason) = if self.target_kbps > limit {
            (limit, "orçamento de upload por espectador")
        } else if viewers > 0 && fraction_lost.is_some_and(|loss| loss >= 0.025) {
            let retained = if fraction_lost.is_some_and(|loss| loss >= 0.08) {
                60
            } else {
                78
            };
            (
                (self.target_kbps * retained / 100).max(MIN_VIDEO_KBPS),
                "perda de pacotes",
            )
        } else if encoder_slow {
            (
                (self.target_kbps * 9 / 10).max(MIN_VIDEO_KBPS),
                "codificador abaixo da taxa de captura",
            )
        } else if viewers == 0 || fraction_lost.is_some_and(|loss| loss < 0.01) {
            (
                (self.target_kbps + 180).min(limit),
                "recuperação da qualidade",
            )
        } else {
            return None;
        };
        let target = target.min(limit);
        if target == self.target_kbps {
            return None;
        }
        self.target_kbps = target;
        Some((target, reason))
    }
}

fn video_budget(upload: Option<u32>, viewers: usize) -> u32 {
    let upload = u64::from(upload.unwrap_or(DEFAULT_UPLOAD_KBPS));
    (upload * 75 / 100 / viewers.max(1) as u64)
        .saturating_sub(u64::from(AUDIO_WITH_OVERHEAD_KBPS))
        .max(u64::from(MIN_VIDEO_KBPS)) as u32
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
