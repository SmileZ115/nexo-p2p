use std::{
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gst::prelude::*;
use gst_webrtc::WebRTCStatsType;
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
    last_sample: Instant,
    last_log: Instant,
    pub latest: Option<Sample>,
    silent_samples: u8,
    slow_samples: u8,
}

impl Metrics {
    pub fn attach(pipeline: &gst::Pipeline, encoded: &gst::Element) -> Result<Self> {
        let counters = Arc::new(Counters::default());
        let capture = pipeline
            .by_name("capture_video")
            .context("Fonte de vídeo indisponível.")?;
        let pcm = pipeline
            .by_name("audio_pcm")
            .context("Fonte do áudio PCM indisponível.")?;
        probe(&capture, "src", &counters, |counters, _| {
            counters.captured.fetch_add(1, Relaxed);
        })?;
        probe(encoded, "sink", &counters, |counters, buffer| {
            counters.encoded.fetch_add(1, Relaxed);
            counters
                .video_bytes
                .fetch_add(buffer.size() as u64, Relaxed);
        })?;
        probe(&pcm, "src", &counters, |counters, buffer| {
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
        let now = Instant::now();
        Ok(Self {
            counters,
            last_sample: now,
            last_log: now,
            latest: None,
            silent_samples: 0,
            slow_samples: 0,
        })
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
                    "captura={} fps · encoder={}/{} fps · vídeo={} kb/s · áudio={}",
                    sample.capture_fps,
                    sample.encoded_fps,
                    fps,
                    sample.video_kbps,
                    audio_label(sample)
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
                    "A fonte entregou quadros, mas o encoder ficou abaixo do alvo. Teste um perfil de qualidade menor."
                };
                log.warn("vídeo", source);
            }
        } else {
            self.slow_samples = 0;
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

pub fn poll_network(rtc: &gst::Element, id: String, log: Diagnostics) {
    let promise = gst::Promise::with_change_func(move |reply| {
        let Ok(Some(stats)) = reply else { return };
        for (_, value) in stats.iter() {
            let Ok(stream) = value.get::<gst::Structure>() else {
                continue;
            };
            if stream.get::<WebRTCStatsType>("type").ok() != Some(WebRTCStatsType::RemoteInboundRtp)
            {
                continue;
            }
            let media = match stream.get::<&str>("kind").ok() {
                Some("video") => "vídeo",
                Some("audio") => "áudio",
                _ => "mídia",
            };
            let rtt = milliseconds(&stream, "round-trip-time");
            let jitter = milliseconds(&stream, "jitter");
            let lost = stream
                .get::<i64>("packets-lost")
                .ok()
                .map(|n| n.max(0).to_string());
            if rtt.is_some() || jitter.is_some() || lost.is_some() {
                log.info(
                    "rede",
                    format_args!(
                        "amigo={id} {media} · RTT={} · jitter={} · pacotes perdidos={}",
                        rtt.as_deref().unwrap_or("—"),
                        jitter.as_deref().unwrap_or("—"),
                        lost.as_deref().unwrap_or("—")
                    ),
                );
            }
        }
    });
    rtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &promise]);
}

fn milliseconds(stats: &gst::StructureRef, field: &str) -> Option<String> {
    let seconds = stats.get::<f64>(field).ok()?;
    (seconds.is_finite() && seconds >= 0.0).then(|| format!("{:.0} ms", 1000.0 * seconds))
}

pub fn report_candidates(side: &str, id: &str, sdp: &str, lan: bool, log: &Diagnostics) {
    let mut hosts = 0;
    let mut mapped = 0;
    let mut other = 0;
    for line in sdp
        .lines()
        .filter_map(|line| line.strip_prefix("a=candidate:"))
    {
        let kind = line.split_whitespace().nth(7);
        match kind {
            Some("host") => hosts += 1,
            Some("srflx") => mapped += 1,
            _ => other += 1,
        }
    }
    log.info(
        "ice",
        format_args!(
            "amigo={id} {side} · locais={hosts} · mapeados por STUN={mapped} · outros={other}"
        ),
    );
    if !lan && mapped == 0 {
        log.info("ice", format_args!(
            "amigo={id} {side} sem endereço mapeado por STUN. Conexão LAN ou entre endereços públicos ainda pode funcionar."
        ));
    }
}
