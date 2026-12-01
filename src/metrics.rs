use std::{
    sync::{
        Arc, Mutex,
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
    traffic: Option<(Instant, u64)>,
}

pub type SharedNetwork = Arc<Mutex<Network>>;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Track {
    Video,
    Audio,
}

impl Track {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "video" => Some(Self::Video),
            "audio" => Some(Self::Audio),
            _ => None,
        }
    }

    fn link(self, network: &mut Network) -> &mut Link {
        match self {
            Self::Video => &mut network.video,
            Self::Audio => &mut network.audio,
        }
    }
}

pub fn poll_network(
    rtc: &gst::Element,
    id: String,
    log: Diagnostics,
    snapshot: SharedNetwork,
    incoming: bool,
) {
    // BUNDLE shares the RTP session. Some GStreamer versions label statistics
    // from that session with the kind of whichever pad was traversed last.
    let pads = if incoming {
        rtc.src_pads()
    } else {
        rtc.sink_pads()
    };
    let tracks: Vec<_> = pads
        .iter()
        .filter_map(|pad| {
            let caps = pad.current_caps()?;
            let caps = caps.structure(0)?;
            let codec = caps.get::<&str>("encoding-name").ok()?;
            if !matches!(codec, "VP8" | "H264" | "OPUS") {
                return None;
            }
            Some((
                caps.get::<u32>("ssrc").ok()?,
                Track::from_name(caps.get::<&str>("media").ok()?)?,
            ))
        })
        .collect();
    let promise = gst::Promise::with_change_func(move |reply| {
        let Ok(Some(stats)) = reply else { return };
        let mut previous = snapshot.lock().unwrap();
        let network = read_network(&stats, &tracks, incoming, *previous);
        if previous.sampled_at.is_none() {
            if let Some(path) = ice_path(&stats) {
                log.info("ice", format_args!("amigo={id} · rota escolhida={path}"));
            }
        }
        *previous = network;
        drop(previous);
        for (media, link) in [("vídeo", network.video), ("áudio", network.audio)] {
            if link.packets.is_none() && link.lost_packets.is_none() {
                continue;
            }
            log.info(
                "rede",
                format_args!(
                    "amigo={id} {media} · pacotes={:?} · bytes={:?} · perdidos={:?} · perda no intervalo={} · atrasados={:?} · NACK={:?} · PLI={:?} · RTT={} · jitter={}",
                    link.packets, link.bytes, link.lost_packets,
                    link.fraction_lost.map_or_else(|| "—".into(), |part| format!("{:.2}%", part * 100.0)),
                    link.late, link.nack, link.pli,
                    link.rtt_ms.map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms")),
                    link.jitter_ms.map_or_else(|| "—".into(), |ms| format!("{ms:.1} ms")),
                ),
            );
        }
    });
    rtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &promise]);
}

fn read_network(
    stats: &gst::StructureRef,
    tracks: &[(u32, Track)],
    incoming: bool,
    previous: Network,
) -> Network {
    use WebRTCStatsType::*;
    let (traffic, delivery, packets_field, bytes_field) = if incoming {
        (InboundRtp, InboundRtp, "packets-received", "bytes-received")
    } else {
        (OutboundRtp, RemoteInboundRtp, "packets-sent", "bytes-sent")
    };
    let mut network = Network::default();
    for (_, value) in stats.iter() {
        let Ok(stream) = value.get::<gst::Structure>() else {
            continue;
        };
        let Ok(kind) = stream.get::<WebRTCStatsType>("type") else {
            continue;
        };
        if kind != traffic && kind != delivery {
            continue;
        }
        let ssrc = stream.get::<u32>("ssrc").ok();
        let exact = tracks
            .iter()
            .find_map(|&(id, track)| (ssrc == Some(id)).then_some(track));
        let track = exact.or_else(|| {
            let fallback = Track::from_name(stream.get::<&str>("kind").ok()?)?;
            // Known primary track: skip retransmission/secondary SSRCs.
            (!tracks.iter().any(|&(_, track)| track == fallback)).then_some(fallback)
        });
        let Some(track) = track else { continue };
        let link = track.link(&mut network);
        if kind == traffic {
            link.packets = stream.get::<u64>(packets_field).ok();
            link.bytes = stream.get::<u64>(bytes_field).ok();
            link.nack = stream.get::<u32>("nack-count").ok();
            link.pli = stream.get::<u32>("pli-count").ok();
        }
        if kind == delivery {
            link.rtt_ms = milliseconds(&stream, "round-trip-time");
            link.jitter_ms = milliseconds(&stream, "jitter");
            link.lost_packets = stream.get::<i64>("packets-lost").ok().map(|n| n.max(0));
            link.fraction_lost = stream
                .get::<f64>("fraction-lost")
                .ok()
                .filter(|part| (0.0..=1.0).contains(part));
            link.late = stream.get::<u64>("packets-discarded").ok();
        }
    }
    for (link, old) in [
        (&mut network.video, previous.video),
        (&mut network.audio, previous.audio),
    ] {
        if let (Some(packets), Some(before), Some(lost), Some(prior)) = (
            link.packets,
            old.packets,
            link.lost_packets,
            old.lost_packets,
        ) {
            if packets > before && lost >= prior {
                let missing = (lost - prior) as f64;
                let expected = (packets - before) as f64 + if incoming { missing } else { 0.0 };
                let measured = (missing / expected).min(1.0);
                // WebRTC's first remote-inbound report may contain the whole
                // RTP sequence gap from before a late viewer joined. Once
                // cumulative counters exist, the interval delta is the only
                // useful congestion signal; the raw fraction can also remain
                // stale for several reports and would punish every viewer.
                link.fraction_lost = Some(measured);
            } else {
                link.fraction_lost = None;
            }
        } else if link.packets.is_some() && link.lost_packets.is_some() {
            // Establish a baseline before adapting. Treating the first
            // cumulative packets-lost value as a current interval caused a
            // new viewer to collapse a healthy 720p stream down to 236p.
            link.fraction_lost = None;
        }
    }
    let time = Instant::now();
    network.sampled_at = Some(time);
    let bytes = [network.video.bytes, network.audio.bytes]
        .into_iter()
        .flatten()
        .reduce(u64::saturating_add);
    if let Some(bytes) = bytes {
        network.traffic = Some((time, bytes));
        if let Some((start, last)) = previous.traffic {
            if bytes >= last && time > start {
                network.kbps = Some(
                    ((bytes - last) as f64 * 8.0 / (time - start).as_secs_f64() / 1000.0).round()
                        as u32,
                );
            }
        }
    }
    network
}

fn ice_path(stats: &gst::StructureRef) -> Option<String> {
    let pair = stats
        .iter()
        .filter_map(|(_, value)| value.get::<gst::Structure>().ok())
        .find_map(|entry| {
            stats
                .get::<gst::Structure>(entry.get::<&str>("selected-candidate-pair-id").ok()?)
                .ok()
        })?;
    let candidate = |field| {
        let entry = stats
            .get::<gst::Structure>(pair.get::<&str>(field).ok()?)
            .ok()?;
        let kind = match entry.get::<&str>("candidate-type").ok()? {
            "host" => "local",
            "srflx" => "STUN",
            "prflx" => "descoberto",
            "relay" => "relay",
            _ => "outro",
        };
        let protocol = match entry.get::<&str>("protocol").ok() {
            Some("udp") => "UDP",
            Some("tcp") => "TCP",
            _ => "?",
        };
        Some(format!("{kind}/{protocol}"))
    };
    Some(format!(
        "{} → {}",
        candidate("local-candidate-id")?,
        candidate("remote-candidate-id")?
    ))
}

#[cfg(test)]
#[test]
fn bundled_stats_follow_ssrc_and_count_loss_for_each_track() {
    gst::init().unwrap();
    let inbound = |ssrc: u32, packets: u64, lost: i64| {
        gst::Structure::builder("rtp")
            .field("type", WebRTCStatsType::InboundRtp)
            .field("kind", "audio")
            .field("ssrc", ssrc)
            .field("packets-received", packets)
            .field("packets-lost", lost)
            .build()
    };
    let tracks = [(41, Track::Video), (42, Track::Audio)];
    let before = gst::Structure::builder("webrtc")
        .field("video", inbound(41, 500, 0))
        .field("audio", inbound(42, 500, 0))
        .build();
    let after = gst::Structure::builder("webrtc")
        .field("video", inbound(41, 590, 10))
        .field("audio", inbound(42, 600, 0))
        .field("rtx", inbound(43, 90, 50))
        .build();
    let baseline = read_network(&before, &tracks, true, Network::default());
    let network = read_network(&after, &tracks, true, baseline);
    assert_eq!(network.video.fraction_lost, Some(0.1));
    assert_eq!(network.audio.fraction_lost, Some(0.0));
    assert_eq!(network.audio.lost_packets, Some(0));
}

#[cfg(test)]
#[test]
fn first_remote_loss_counter_is_only_a_baseline() {
    gst::init().unwrap();
    let outbound = |packets: u64| {
        gst::Structure::builder("outbound")
            .field("type", WebRTCStatsType::OutboundRtp)
            .field("kind", "video")
            .field("ssrc", 81_u32)
            .field("packets-sent", packets)
            .field("bytes-sent", packets * 1200)
            .build()
    };
    let remote = |lost: i64, raw: f64| {
        gst::Structure::builder("remote")
            .field("type", WebRTCStatsType::RemoteInboundRtp)
            .field("kind", "video")
            .field("ssrc", 81_u32)
            .field("packets-lost", lost)
            .field("fraction-lost", raw)
            .build()
    };
    let sample = |packets, lost, raw| {
        gst::Structure::builder("webrtc")
            .field("outbound", outbound(packets))
            .field("remote", remote(lost, raw))
            .build()
    };
    let tracks = [(81, Track::Video)];
    let baseline = read_network(
        &sample(500, 2_151, 0.39),
        &tracks,
        false,
        Network::default(),
    );
    assert_eq!(baseline.video.fraction_lost, None);

    let healthy = read_network(&sample(600, 2_151, 0.39), &tracks, false, baseline);
    assert_eq!(healthy.video.fraction_lost, Some(0.0));

    let loss = read_network(&sample(690, 2_161, 0.39), &tracks, false, healthy);
    assert!((loss.video.fraction_lost.unwrap() - 10.0 / 90.0).abs() < 0.000_1);
}

fn milliseconds(stats: &gst::StructureRef, field: &str) -> Option<f64> {
    let seconds = stats.get::<f64>(field).ok()?;
    (seconds.is_finite() && seconds >= 0.0).then_some(1000.0 * seconds)
}

pub fn report_candidates(side: &str, id: &str, sdp: &str, lan: bool, log: &Diagnostics) {
    let mut hosts = 0;
    let mut mapped = 0;
    let mut relayed = 0;
    let mut other = 0;
    for line in sdp
        .lines()
        .filter_map(|line| line.strip_prefix("a=candidate:"))
    {
        let kind = line.split_whitespace().nth(7);
        match kind {
            Some("host") => hosts += 1,
            Some("srflx") => mapped += 1,
            Some("relay") => relayed += 1,
            _ => other += 1,
        }
    }
    log.info(
        "ice",
        format_args!(
            "amigo={id} {side} · locais={hosts} · mapeados por STUN={mapped} · retransmitidos por TURN={relayed} · outros={other}"
        ),
    );
    if !lan && mapped == 0 {
        log.info("ice", format_args!(
            "amigo={id} {side} sem endereço mapeado por STUN. Conexão LAN ou entre endereços públicos ainda pode funcionar."
        ));
    }
}
