use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::media::{PRESETS, Preset};

const DEFAULT_UPLOAD_KBPS: u32 = 5_500;
const AUDIO_WITH_OVERHEAD_KBPS: u32 = 160;
const MIN_VIDEO_KBPS: u32 = 420;

#[derive(Clone, Copy)]
pub enum Quality {
    Preset(Preset),
    Auto { upload_kbps: Option<u32> },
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
        }
    }

    pub fn initial(self, gpu: bool, threads: usize) -> Preset {
        let upload_kbps = match self {
            Self::Preset(preset) => return preset,
            Self::Auto { upload_kbps } => upload_kbps,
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
        let Quality::Auto { upload_kbps } = quality else {
            return None;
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
        fraction_lost: f64,
        encoder_slow: bool,
    ) -> Option<(u32, &'static str)> {
        if self.last_update.elapsed() < Duration::from_secs(5) {
            return None;
        }
        self.last_update = Instant::now();
        let limit = self
            .initial_kbps
            .min(video_budget(self.upload_kbps, total_viewers));
        let (target, reason) = if self.target_kbps > limit {
            (limit, "orçamento de upload por espectador")
        } else if viewers > 0 && fraction_lost >= 0.035 {
            (
                (self.target_kbps * 3 / 4).max(MIN_VIDEO_KBPS),
                "perda de pacotes",
            )
        } else if encoder_slow {
            (
                (self.target_kbps * 9 / 10).max(MIN_VIDEO_KBPS),
                "codificador abaixo da taxa de captura",
            )
        } else {
            (
                (self.target_kbps + 180).min(limit),
                "recuperação da qualidade",
            )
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
