use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gst::prelude::*;
use serde::Serialize;

use crate::diagnostics::Diagnostics;

#[derive(Default)]
struct Counters {
    captured: AtomicU64,
    encoded: AtomicU64,
    video_bytes: AtomicU64,
    audio_buffers: AtomicU64,
    audio_peak: AtomicU32,
}

#[derive(Clone, Copy, Serialize)]
pub struct Sample {
    pub capture_fps: u32,
    pub encoded_fps: u32,
    pub video_kbps: u32,
    pub audio_buffers: u64,
    pub audio_dbfs: Option<f64>,
}

pub struct Metrics {
    counters: Arc<Counters>,
    source_pad: gst::Pad,
    has_audio: bool,
    last_sample: Instant,
    last_log: Instant,
    pub latest: Option<Sample>,
    silent_samples: u8,
    slow_samples: u8,
}

impl Metrics {
    pub fn started(&self) -> (bool, bool) {
        (
            self.counters.encoded.load(Relaxed) > 0,
            self.counters.audio_buffers.load(Relaxed) > 0,
        )
    }

    pub fn attach(pipeline: &gst::Pipeline, encoded: &gst::Element) -> Result<Self> {
        let counters = Arc::new(Counters::default());
        let capture = pipeline
            .by_name("capture_video")
            .context("Fonte de vídeo indisponível.")?;
        let pcm = pipeline.by_name("audio_pcm");
        let source_pad = capture
            .static_pad("src")
            .context("Saída da captura indisponível.")?;
        probe(&capture, "src", &counters, |counters, _| {
            counters.captured.fetch_add(1, Relaxed);
        })?;
        probe(encoded, "sink", &counters, |counters, buffer| {
            counters.encoded.fetch_add(1, Relaxed);
            counters
                .video_bytes
                .fetch_add(buffer.size() as u64, Relaxed);
        })?;
        if let Some(pcm) = &pcm {
            probe(pcm, "src", &counters, |counters, buffer| {
                counters.audio_buffers.fetch_add(1, Relaxed);
                if let Ok(samples) = buffer.map_readable() {
                    let peak = samples
                        .as_slice()
                        .chunks_exact(2)
                        .map(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs())
                        .max()
                        .unwrap_or(0);
                    counters.audio_peak.fetch_max(u32::from(peak), Relaxed);
                }
            })?;
        }
        let now = Instant::now();
        Ok(Self {
            counters,
            source_pad,
            has_audio: pcm.is_some(),
            last_sample: now,
            last_log: now,
            latest: None,
            silent_samples: 0,
            slow_samples: 0,
        })
    }

    pub fn source_size(&self) -> Option<(u32, u32)> {
        let caps = self.source_pad.current_caps()?;
        let raw = caps.structure(0)?;
        let width = u32::try_from(raw.get::<i32>("width").ok()?).ok()?;
        let height = u32::try_from(raw.get::<i32>("height").ok()?).ok()?;
        (width > 0 && height > 0).then_some((width, height))
    }

    pub fn poll(&mut self, fps: u32, log: &Diagnostics) {
        let elapsed = self.last_sample.elapsed();
        if elapsed < Duration::from_secs(2) {
            return;
        }
        let rate = |value| (value as f64 / elapsed.as_secs_f64()).round() as u32;
        let peak = self.counters.audio_peak.swap(0, Relaxed);
        let sample = Sample {
            capture_fps: rate(self.counters.captured.swap(0, Relaxed)),
            encoded_fps: rate(self.counters.encoded.swap(0, Relaxed)),
            video_kbps: rate(self.counters.video_bytes.swap(0, Relaxed) * 8) / 1000,
            audio_buffers: self.counters.audio_buffers.swap(0, Relaxed),
            audio_dbfs: (peak > 0).then(|| 20.0 * (f64::from(peak) / 32768.0).log10()),
        };
        self.latest = Some(sample);
        self.last_sample = Instant::now();
        if self.last_log.elapsed() >= Duration::from_secs(6) {
            log.info(
                "mídia",
                format_args!(
                    "captura={} · {} fps · encoder={}/{} fps · vídeo={} kb/s · áudio={}",
                    self.source_size()
                        .map_or_else(|| "dimensões pendentes".into(), |(w, h)| format!("{w}×{h}")),
                    sample.capture_fps,
                    sample.encoded_fps,
                    fps,
                    sample.video_kbps,
                    if self.has_audio {
                        audio_label(sample)
                    } else {
                        "desativado".into()
                    }
                ),
            );
            self.last_log = Instant::now();
        }

        if sample.encoded_fps * 4 < fps * 3 {
            self.slow_samples = self.slow_samples.saturating_add(1);
            if self.slow_samples == 3 {
                let source = if sample.capture_fps * 4 < fps * 3 {
                    "A fonte entregou menos quadros. Isso pode ocorrer com a tela parada, especialmente no Wayland."
                } else {
                    "A fonte entregou quadros e a codificação ficou abaixo do alvo de FPS."
                };
                log.warn("vídeo", source);
            }
        } else {
            self.slow_samples = 0;
        }

        if let Some((dropped, cause)) = frame_drop_report(sample.capture_fps, sample.encoded_fps, fps) {
            log.info(
                "mídia",
                format_args!("frames_dropados={dropped} · motivo={cause}"),
            );
        }
        if !self.has_audio {
            return;
        }
        if sample.audio_dbfs.unwrap_or(f64::NEG_INFINITY) < -65.0 {
            self.silent_samples = self.silent_samples.saturating_add(1);
            if self.silent_samples == 5 {
                log.warn("áudio", if sample.audio_buffers == 0 {
                    "A fonte de áudio deixou de entregar amostras. Confira se a saída de som continua conectada."
                } else {
                    "A captura recebeu sinal silencioso. Se o jogo estiver tocando, confirme que ele usa a saída padrão do sistema."
                });
            }
        } else {
            if self.silent_samples >= 5 {
                log.info("áudio", "O sinal de áudio voltou a ser captado.");
            }
            self.silent_samples = 0;
        }
    }
}

fn audio_label(sample: Sample) -> String {
    match sample.audio_dbfs {
        Some(db) => format!("{db:.1} dBFS de pico ({} blocos)", sample.audio_buffers),
        None if sample.audio_buffers > 0 => format!("silencioso ({} blocos)", sample.audio_buffers),
        None => "sem amostras".to_owned(),
    }
}

fn probe(
    element: &gst::Element,
    pad: &str,
    counters: &Arc<Counters>,
    sample: impl Fn(&Counters, &gst::BufferRef) + Send + Sync + 'static,
) -> Result<()> {
    let counters = counters.clone();
    element
        .static_pad(pad)
        .context("Ponto de medição indisponível.")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if let Some(buffer) = info.buffer() {
                sample(&counters, buffer);
            }
            gst::PadProbeReturn::Ok
        })
        .context("Falha ao iniciar a medição de mídia.")?;
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub struct Link {
    pub rtt_ms: Option<f64>,
    pub jitter_ms: Option<f64>,
    pub lost_packets: Option<i64>,
    pub fraction_lost: Option<f64>,
    pub late: Option<u64>,
    pub nack: Option<u32>,
    pub pli: Option<u32>,
    pub packets: Option<u64>,
    pub bytes: Option<u64>,
}

#[derive(Clone, Copy, Default)]
pub struct Network {
    pub video: Link,
    pub audio: Link,
    pub kbps: Option<u32>,
    pub sampled_at: Option<Instant>,
}

fn frame_drop_report(
    capture_fps: u32,
    encoded_fps: u32,
    target_fps: u32,
) -> Option<(u32, &'static str)> {
    let expected = capture_fps.min(target_fps);
    if expected > encoded_fps + 1 {
        let dropped = expected - encoded_fps;
        let cause = if encoded_fps * 4 < expected * 3 {
            "encoder_lento"
        } else {
            "fila_cheia"
        };
        Some((dropped, cause))
    } else {
        None
    }
}

pub type SharedNetwork = Arc<Mutex<Network>>;

#[cfg(test)]
mod tests {
    use super::frame_drop_report;

    #[test]
    fn rate_limited_capture_does_not_report_drops() {
        assert_eq!(frame_drop_report(60, 30, 30), None);
    }

    #[test]
    fn slow_encoder_reports_encoder_lento() {
        assert_eq!(frame_drop_report(25, 3, 30), Some((22, "encoder_lento")));
    }

    #[test]
    fn minor_drop_near_target_reports_fila_cheia() {
        assert_eq!(frame_drop_report(30, 25, 30), Some((5, "fila_cheia")));
    }
}

