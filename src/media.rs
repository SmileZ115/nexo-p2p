use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::prelude::*;
use serde::Serialize;
use uuid::Uuid;

use janjinha_core::keyframe::{KeyframePacer, Request as KeyframeRequest};

use crate::{
    audio,
    capture::{self, Capture, CaptureSource},
    diagnostics::Diagnostics,
    display::Target,
    metrics::{self, Metrics, Sample},
    moq,
    preferences::{OpusMode, OpusSettings, VideoEncoder},
    preview::Preview,
    quality::{self, Adaptive, Performance, Quality},
    signal::{Kind, Signal},
};

static SAVED_TURN: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

pub fn set_saved_turn(value: Option<String>) {
    if let Ok(mut saved) = SAVED_TURN.write() {
        *saved = value;
    }
}

pub const MAX_PEERS: usize = 8;
/// At most one forced keyframe per broadcast per interval, however many
/// viewers ask (every encoder already emits one per GOP of `fps` frames).
const MIN_FORCED_KEYFRAME_INTERVAL: Duration = Duration::from_secs(1);
const ENCODER_TIMEOUT: Duration = Duration::from_secs(8);

pub use janjinha_core::preset::{PRESETS, Preset};

use janjinha_core::codec::{self, CodecSwitch, Encoders, VideoCodec as Codec, VideoFormat};

/// GStreamer side of a codec: live bitrate changes on its encoder element.
trait EncoderBitrate {
    fn set_bitrate(self, encoder: &gst::Element, kbps: u32);
}

impl EncoderBitrate for Codec {
    fn set_bitrate(self, encoder: &gst::Element, kbps: u32) {
        match self {
            Self::Vp8 => encoder.set_property("target-bitrate", (kbps * 1000) as i32),
            Self::H264Gpu | Self::H265Gpu | Self::Av1Gpu => {
                let kbps_str = kbps.to_string();
                encoder.set_property_from_str("bitrate", &kbps_str);
                if encoder.has_property("max-bitrate") {
                    encoder.set_property_from_str("max-bitrate", &kbps_str);
                }
            }
            Self::OpenH264 => {
                let bps = (kbps * 1000).to_string();
                encoder.set_property_from_str("bitrate", &bps);
                if encoder.has_property("max-bitrate") {
                    encoder.set_property_from_str("max-bitrate", &bps);
                }
            }
        }
    }
}

pub struct Broadcast {
    id: Uuid,
    title: String,
    pipeline: gst::Pipeline,
    audio: Option<gst::Element>,
    rate_limit: RateLimit,
    setup: BroadcastOptions,
    captured_audio: Option<audio::Source>,
    codec: Codec,
    /// When to move to another codec, as viewers join and leave.
    switch: CodecSwitch,
    /// Whether frames reach the encoder in D3D11 GPU memory.
    d3d_capture: bool,
    /// Threads for a software encoder.
    threads: usize,
    preset: Preset,
    requested: Preset,
    nominal: Preset,
    display: usize,
    lan: bool,
    publisher: Arc<moq::Publisher>,
    log: Diagnostics,
    metrics: Metrics,
    target: Target,
    audio_source: &'static str,
    nick: String,
    adaptive: Adaptive,
    app_audio: Option<audio::AppCapture>,
    _capture: Option<Capture>,
    started: Instant,
    last_keyframe: Instant,
    request_keyframe: Arc<dyn Fn() + Send + Sync>,
    preview: Preview,
}

#[derive(Clone)]
pub struct BroadcastOptions {
    pub id: Uuid,
    pub title: String,
    pub nick: String,
    pub quality: Quality,
    pub performance: Option<Performance>,
    pub lan: bool,
    pub hardware: bool,
    pub encoder: VideoEncoder,
    pub opus: OpusSettings,
    pub revision: u64,
    pub preview: bool,
    pub parallel: usize,
    pub camera_effects: crate::camera::Effects,
}

#[derive(Clone, Serialize)]
pub struct BroadcastStatus {
    pub id: Uuid,
    pub title: String,
    pub revision: u64,
    pub codec: &'static str,
    display: usize,
    pub preset: Preset,
    pub peers: Vec<PeerStatus>,
    pub source: &'static str,
    pub audio_source: &'static str,
    pub audio_enabled: bool,
    pub metrics: Option<Sample>,
    pub nick: String,
    pub target_kbps: u32,
    pub automatic: bool,
    pub source_size: (u32, u32),
    #[serde(skip)]
    pub preview: Preview,
}

#[derive(Clone, Serialize)]
pub struct PeerStatus {
    pub id: Uuid,
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite: Option<String>,
    #[serde(skip)]
    pub network: metrics::Network,
    pub nick: Option<String>,
}

struct FrameRate {
    period: Duration,
    next: Option<Instant>,
}

impl FrameRate {
    fn new(fps: u32) -> Self {
        Self {
            period: Duration::from_secs(1) / fps,
            next: None,
        }
    }

    fn accepts(&mut self, now: Instant) -> bool {
        let deadline = self.next.get_or_insert(now);
        let tolerance = (self.period / 8).min(Duration::from_millis(2));
        if now + tolerance < *deadline {
            return false;
        }
        // Keep the cadence through jitter without replaying frames missed in a stall.
        *deadline += self.period;
        if now >= *deadline {
            *deadline = now + self.period;
        }
        true
    }
}

type RateLimit = Arc<Mutex<Option<FrameRate>>>;

fn limit_frame_rate(pad: &gst::Pad, fps: Option<u32>) -> Result<RateLimit> {
    let limit = Arc::new(Mutex::new(fps.map(FrameRate::new)));
    let control = limit.clone();
    let clock = Instant::now();
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Ok(mut limiter) = control.lock() else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(rate) = limiter.as_mut() else {
            return gst::PadProbeReturn::Ok;
        };
        let timestamp = info
            .buffer()
            .and_then(|buffer| buffer.pts())
            .map_or_else(Instant::now, |pts| {
                clock + Duration::from_nanos(pts.nseconds())
            });
        if !rate.accepts(timestamp) {
            return gst::PadProbeReturn::Drop;
        }
        if let Some(buffer) = info.buffer_mut() {
            buffer
                .make_mut()
                .set_duration(gst::ClockTime::from_nseconds(rate.period.as_nanos() as u64));
        }
        gst::PadProbeReturn::Ok
    })
    .context("Não foi possível configurar o limite de FPS.")?;
    Ok(limit)
}

#[cfg(test)]
#[test]
fn frame_rate_paces_capture_and_discards_after_a_stall() {
    let start = Instant::now();
    let mut rate = FrameRate::new(30);
    let count = (0..120)
        .filter(|frame| rate.accepts(start + Duration::from_nanos(frame * 1_000_000_000 / 60)))
        .count();
    assert_eq!(count, 60);
    let mut film = FrameRate::new(24);
    let frames = (0..360)
        .filter(|frame| film.accepts(start + Duration::from_nanos(frame * 1_000_000_000 / 60)))
        .count();
    assert_eq!(frames, 144);
    let after_stall = start + Duration::from_secs(5);
    assert!(rate.accepts(after_stall));
    assert!(!rate.accepts(after_stall + Duration::from_millis(1)));
}

pub fn record_runtime(log: &Diagnostics) {
    let record = |kind, elements: &[&str]| {
        let entries: Vec<_> = elements
            .iter()
            .map(|name| {
                let version = gst::ElementFactory::find(name)
                    .and_then(|factory| factory.plugin())
                    .map_or_else(|| "indisponível".into(), |plugin| plugin.version());
                format!("{name}={version}")
            })
            .collect();
        log.environment("plugins", format_args!("{kind} · {}", entries.join(" · ")));
    };
    #[cfg(target_os = "linux")]
    record("Captura", &["pipewiresrc", "ximagesrc", "pulsesrc"]);
    #[cfg(windows)]
    record(
        "Captura",
        &["d3d11screencapturesrc", "wasapi2src", "wasapisrc"],
    );
    #[cfg(target_os = "linux")]
    record("Aceleração", &["vah264enc", "vah264lpenc"]);
    #[cfg(windows)]
    record("Aceleração", &["amfh264enc", "mfh264enc", "d3d11convert"]);
    record("Rede", &["appsink", "appsrc"]);
    #[cfg(windows)]
    record("Webcam", &["mfvideosrc", "videorate"]);
    record(
        "Codecs",
        &[
            "vp8enc",
            "vp8dec",
            "openh264enc",
            "openh264dec",
            "opusenc",
            "opusdec",
        ],
    );
}

pub fn check_runtime(test_pattern: bool) -> Result<()> {
    let mut needed = vec!["opusenc", "vp8enc", "appsrc", "appsink"];
    if test_pattern {
        needed.extend(["videotestsrc", "audiotestsrc"]);
    }
    for element in needed {
        capture::require(element)?;
    }
    Ok(())
}

#[cfg(windows)]
pub fn configure_portable_runtime() -> Result<()> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().context("Pasta do executável indisponível.")?;
    let plugins = root.join("lib").join("gstreamer-1.0");
    let scanner = root.join("gst-plugin-scanner.exe");
    if plugins.is_dir() && scanner.is_file() {
        // This runs before GStreamer or Tokio can start threads.
        unsafe {
            std::env::set_var("GST_PLUGIN_PATH_1_0", "");
            std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", plugins);
            std::env::set_var("GST_PLUGIN_SCANNER_1_0", scanner);
            std::env::set_var("GIO_MODULE_DIR", root.join("lib/gio/modules"));
        }
    }
    Ok(())
}

impl Broadcast {
    pub fn start(
        capture: Capture,
        audio: Option<audio::Source>,
        options: BroadcastOptions,
        log: Diagnostics,
    ) -> Result<Self> {
        let mut capture = capture;
        #[cfg(windows)]
        if let Target::Windows {
            handle,
            window: true,
        } = capture.display.target
        {
            let (width, height) = crate::display::window_size(handle)
                .context("A janela saiu, está minimizada ou ficou pequena demais. Restaure-a e selecione novamente.")?;
            capture.display.width = width;
            capture.display.height = height;
        }
        let test = matches!(capture.display.target, Target::Test);
        let threads = encoder_threads(&options);
        // The most efficient GPU codec first; the last one is software.
        let candidates = codec::candidates(options.encoder, available_encoders(options.hardware));
        let first = *candidates
            .first()
            .context("Nenhum codificador de vídeo disponível.")?;
        let requested = |codec: Codec| {
            let measured = options
                .performance
                .as_ref()
                .filter(|report| report.encoder == codec.label())
                .map(|report| report.encoder_fps);
            let capacity = measured.unwrap_or_else(|| match codec {
                _ if codec.is_gpu() => 100,
                _ if threads >= 8 => 85,
                _ if threads >= 4 => 54,
                _ if threads >= 2 => 35,
                _ => 24,
            });
            options.quality.initial(
                capacity,
                if measured.is_some() {
                    options.parallel
                } else {
                    1
                },
            )
        };
        let preset = |capture: &Capture, codec| {
            fit(
                requested(codec),
                capture.display.width,
                capture.display.height,
            )
        };
        let camera_profile = preset(&capture, first);
        capture.start_camera(camera_profile, options.camera_effects)?;
        if let Some(audio::Source::Applications(apps)) = audio.as_ref() {
            log.info(
                "áudio",
                format_args!(
                    "Aplicativos selecionados · {}",
                    apps.iter()
                        .enumerate()
                        .map(|(index, app)| format!("{}={} [{}]", index + 1, app.label, app.key))
                        .collect::<Vec<_>>()
                        .join(" · ")
                ),
            );
        }
        let audio_candidates: Vec<(String, &'static str)> = match audio.as_ref() {
            Some(source) => {
                if test {
                    vec![(
                        "audiotestsrc name=capture_audio is-live=true freq=440 volume=0.15".into(),
                        "tom de teste",
                    )]
                } else {
                    source
                        .pipeline_candidates()
                        .context("Falha ao configurar a fonte de áudio")?
                }
            }
            None => Vec::new(),
        };
        let open = |capture: &Capture, codec, preset, encoder: Option<String>| {
            let video = video_source(capture, preset, codec)?;
            let encoder = encoder.map_or_else(|| encoder_pipeline(codec, preset, threads), Ok)?;
            if audio_candidates.is_empty() {
                return Self::open(
                    &video,
                    &encoder,
                    None,
                    None,
                    "sem áudio",
                    codec,
                    preset,
                    capture,
                    &options,
                    log.clone(),
                );
            }
            let mut last_audio_error = None;
            for (audio_pipe, label) in &audio_candidates {
                match Self::open(
                    &video,
                    &encoder,
                    Some(audio_pipe.as_str()),
                    audio.as_ref(),
                    label,
                    codec,
                    preset,
                    capture,
                    &options,
                    log.clone(),
                ) {
                    Ok(broadcast) => return Ok(broadcast),
                    Err(error) if error.downcast_ref::<AudioStartupError>().is_some() => {
                        log.warn(
                            "áudio",
                            format_args!(
                                "Falha ao iniciar áudio ({label}) · {error} · tentando alternativa."
                            ),
                        );
                        last_audio_error = Some(error);
                    }
                    Err(error) => return Err(error),
                }
            }
            if let Some(last_err) = last_audio_error {
                log.warn(
                    "áudio",
                    format_args!(
                        "Não foi possível iniciar a captura de áudio · {last_err} · continuando somente com vídeo."
                    ),
                );
            }
            Self::open(
                &video,
                &encoder,
                None,
                None,
                "sem áudio",
                codec,
                preset,
                capture,
                &options,
                log.clone(),
            )
        };
        let mut switch = CodecSwitch::new(candidates.clone(), first);
        let mut accelerated = None;
        for codec in candidates.iter().copied().filter(|codec| codec.is_gpu()) {
            let profile = preset(&capture, codec);
            for encoder in hardware_encoders(codec.format(), profile) {
                let factory = encoder
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                match open(&capture, codec, profile, Some(encoder)) {
                    Ok(broadcast) => {
                        accelerated = Some(broadcast);
                        break;
                    }
                    Err(error) => {
                        log.warn(
                            "vídeo",
                            format_args!("Não foi possível iniciar {factory} · {error:#}"),
                        );
                        #[cfg(target_os = "linux")]
                        capture.refresh_remote()?;
                    }
                }
            }
            if accelerated.is_some() {
                break;
            }
            switch.failed(codec);
        }
        let mut broadcast = match accelerated {
            Some(broadcast) => broadcast,
            None => {
                let codec = *candidates
                    .last()
                    .context("Nenhum codificador de vídeo disponível.")?;
                open(&capture, codec, preset(&capture, codec), None)?
            }
        };
        switch.switched(broadcast.codec);
        broadcast.switch = switch;
        broadcast.name_offered_codec();
        let preset = broadcast.preset;
        broadcast.requested = requested(broadcast.codec);
        if broadcast.adaptive.network {
            let adaptive = &broadcast.adaptive;
            log.info("desempenho", format_args!(
                "Automático · núcleos disponíveis={threads} · perfil={} · upload={} · vídeo={} kb/s",
                preset.id,
                adaptive.upload_kbps.map_or_else(|| "estimativa inicial".into(), |kbps| format!("{kbps} kb/s")),
                preset.kbps,
            ));
        }
        log.info(
            "captura",
            format_args!(
                "Captura iniciada · fonte={} · {}×{} a {} fps · {} · áudio={}{}",
                capture.display.target.name(),
                preset.width,
                preset.height,
                preset.fps,
                broadcast.codec.label(),
                broadcast.audio_source,
                broadcast.captured_audio.as_ref().map_or_else(String::new, |_| format!(
                    " · Opus {} {} kb/s",
                    if options.opus.stereo {
                        "estéreo"
                    } else {
                        "mono"
                    },
                    options.opus.kbps,
                )),
            ),
        );
        broadcast._capture = Some(capture);
        Ok(broadcast)
    }

    fn open(
        video: &str,
        encoder: &str,
        audio_pipeline: Option<&str>,
        audio: Option<&audio::Source>,
        audio_source: &'static str,
        codec: Codec,
        preset: Preset,
        capture: &Capture,
        options: &BroadcastOptions,
        log: Diagnostics,
    ) -> Result<Self> {
        #[cfg(not(windows))]
        let d3d_capture = false;
        #[cfg(windows)]
        let d3d_capture = matches!(capture.display.target, Target::Windows { .. });
        let preview_input = if d3d_capture {
            "d3d11convert ! video/x-raw(memory:D3D11Memory),format=BGRA,width=(int)[1,960] ! d3d11download ! "
        } else {
            ""
        };
        let audio_branch = audio_pipeline.map_or_else(String::new, |source| {
            let opus = options.opus;
            let channels = if opus.stereo { 2 } else { 1 };
            let mode = if opus.mode == OpusMode::Voice { "voice" } else { "generic" };
            let fec = opus.fec;
            let dtx = opus.dtx;
            let loss = if fec { 15 } else { 0 };
            format!(
                "{source} ! audioconvert ! audioresample ! \
                 capsfilter name=audio_pcm caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels={channels} ! \
                 opusenc audio-type={mode} frame-size=20 bitrate={} inband-fec={fec} dtx={dtx} packet-loss-percentage={loss} ! \
                 tee name=audio allow-not-linked=true ! \
                 queue max-size-buffers=8 leaky=downstream ! \
                 appsink name=audio_moq max-buffers=8 drop=true sync=false async=false enable-last-sample=false wait-on-eos=false",
                opus.kbps * 1000,
            )
        });
        let encode = encode_branch(codec, preset, d3d_capture, encoder);
        let description = format!(
            "{video} ! tee name=raw_video ! \
             queue name=encoder_queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             {encode} ! tee name=video allow-not-linked=true ! \
             queue max-size-buffers=4 leaky=downstream ! \
             appsink name=video_moq max-buffers=4 drop=true sync=false async=false enable-last-sample=false wait-on-eos=false \
             raw_video. ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             valve name=preview_gate drop=true drop-mode=forward-sticky-events ! \
             {preview_input}videoconvertscale ! video/x-raw,format=RGBA,width=(int)[1,960],pixel-aspect-ratio=1/1 ! \
             appsink name=preview_frames max-buffers=1 drop=true sync=false async=false enable-last-sample=false wait-on-eos=false \
             {audio_branch}",
        );
        let pipeline = gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("Falha ao montar a captura."))?;
        if let Some(camera) = &capture.camera {
            let source = pipeline
                .by_name("capture_video")
                .and_downcast::<gst_app::AppSrc>()
                .context("Entrada da webcam indisponível.")?;
            camera.subscribe(&source)?;
        }
        let factory = |name| {
            pipeline
                .by_name(name)
                .and_then(|element| element.factory())
                .map_or_else(|| "indisponível".into(), |factory| factory.name())
        };
        log.info(
            "pipeline",
            format_args!(
                "Fonte={} ({}) · vídeo={}×{} a {} fps, {} kb/s · encoder={} · áudio={} ({})",
                capture.display.target.name(),
                factory("capture_video"),
                preset.width,
                preset.height,
                preset.fps,
                preset.kbps,
                factory("video_encoder"),
                audio_source,
                factory("capture_audio"),
            ),
        );
        #[cfg(target_os = "linux")]
        if capture.display.target.uses_picker() {
            let source = pipeline
                .by_name("capture_video")
                .context("Fonte PipeWire indisponível.")?;
            log.info(
                "pipewire",
                format_args!(
                    "Negociando buffers · mínimo solicitado={} · cópia dos quadros={}",
                    source.property::<i32>("min-buffers"),
                    source.property::<bool>("always-copy"),
                ),
            );
            let pad = source
                .static_pad("src")
                .context("Saída PipeWire indisponível.")?;
            // Some portals switch from a zero PTS to an absolute monotonic PTS.
            // Let PipeWire pace the source and put its frames on our pipeline clock.
            let properties = gst::Structure::builder("capture")
                .field("stream.is-live", "false")
                .build();
            source.set_property("stream-properties", properties);
            let nominal = gst::ClockTime::from_nseconds(1_000_000_000 / u64::from(preset.fps));
            let rate = Mutex::new(FrameRate::new(preset.fps));
            pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                if rate
                    .lock()
                    .is_ok_and(|mut limiter| !limiter.accepts(Instant::now()))
                {
                    return gst::PadProbeReturn::Drop;
                }
                let time = pad
                    .parent_element()
                    .and_then(|source| source.current_running_time());
                if let Some(buffer) = info.buffer_mut() {
                    let buffer = buffer.make_mut();
                    buffer.set_pts(time.unwrap_or(gst::ClockTime::ZERO));
                    buffer.set_dts(gst::ClockTime::NONE);
                    if buffer.duration().is_none() {
                        buffer.set_duration(nominal);
                    }
                }
                gst::PadProbeReturn::Ok
            })
            .context("Falha ao preparar a temporização do PipeWire.")?;
        }
        // A desktop or camera can send variable-rate video even with a fixed
        // target. Keep the source caps and pace the encoder on the buffer PTS.
        let pad = pipeline
            .by_name("encoder_queue")
            .and_then(|queue| queue.static_pad("src"))
            .context("Fila do codificador indisponível.")?;
        let rate_limit = limit_frame_rate(&pad, d3d_capture.then_some(preset.fps))?;
        let video = pipeline.by_name("video").context("Vídeo indisponível.")?;
        let metrics = Metrics::attach(&pipeline, &video)?;
        let preview = Preview::attach(&pipeline, options.preview)?;

        // The encoder changes with the codec: look it up on each request.
        // Weak: the publisher holding this closure is held by the pipeline.
        let kf_pipeline = pipeline.downgrade();
        let force_keyframe: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let Some(pipeline) = kf_pipeline.upgrade() else {
                return;
            };
            let ev = gst_video::UpstreamForceKeyUnitEvent::builder()
                .all_headers(true)
                .build();
            if let Some(enc) = pipeline.by_name("video_encoder") {
                let _ = enc.send_event(ev.clone());
            }
            if let Some(pad) = pipeline
                .by_name("video")
                .and_then(|video| video.static_pad("sink"))
            {
                let _ = pad.push_event(ev);
            }
        });
        let keyframes = Arc::new(Mutex::new(KeyframePacer::new(MIN_FORCED_KEYFRAME_INTERVAL)));
        let request_keyframe = paced_keyframes(keyframes.clone(), force_keyframe);
        let publisher = moq::Publisher::start(
            options.id,
            options.lan,
            codec.codec_name().to_owned(),
            preset.width,
            preset.height,
            preset.fps,
            audio_pipeline.is_some(),
            log.clone(),
            request_keyframe.clone(),
        )?;

        if let Some(video_sink) = pipeline
            .by_name("video_moq")
            .and_downcast::<gst_app::AppSink>()
        {
            let pub_v = publisher.clone();
            let produced = keyframes.clone();
            video_sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let Ok(sample) = sink.pull_sample() else {
                            return Err(gst::FlowError::Error);
                        };
                        // The encoder may have changed since the broadcast started.
                        let format = sample
                            .caps()
                            .and_then(wire_format)
                            .unwrap_or(codec.format());
                        if let Some(buffer) = sample.buffer() {
                            let pts_ms = buffer.pts().map_or(0, |t| t.mseconds());
                            let keyframe = is_video_keyframe(buffer);
                            if keyframe && let Ok(mut pacer) = produced.lock() {
                                pacer.keyframe_produced(Instant::now());
                            }
                            if let Ok(map) = buffer.map_readable() {
                                pub_v.push_video(format, pts_ms, keyframe, map.as_slice().to_vec());
                            }
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
        }

        if let Some(audio_sink) = pipeline
            .by_name("audio_moq")
            .and_downcast::<gst_app::AppSink>()
        {
            let pub_a = publisher.clone();
            audio_sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |sink| {
                        let Ok(sample) = sink.pull_sample() else {
                            return Err(gst::FlowError::Error);
                        };
                        if let Some(buffer) = sample.buffer() {
                            let pts_ms = buffer.pts().map_or(0, |t| t.mseconds());
                            if let Ok(map) = buffer.map_readable() {
                                pub_a.push_audio(pts_ms, map.as_slice().to_vec());
                            }
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
        }

        let mut adaptive = Adaptive::new(options.quality, preset.kbps, Instant::now());
        adaptive.set_format(codec.format());
        let mut active_preset = preset;
        if !options.lan {
            let start_kbps = adaptive.enable_internet_slow_start();
            if start_kbps != preset.kbps {
                if let Some(encoder) = pipeline.by_name("video_encoder") {
                    codec.set_bitrate(&encoder, start_kbps);
                }
                active_preset.kbps = start_kbps;
            }
        }
        let mut broadcast = Self {
            id: options.id,
            title: options.title.clone(),
            audio: pipeline.by_name("audio"),
            rate_limit,
            setup: options.clone(),
            captured_audio: audio.cloned(),
            pipeline,
            codec,
            switch: CodecSwitch::new(vec![codec], codec),
            d3d_capture,
            threads: encoder_threads(options),
            preset: active_preset,
            requested: preset,
            nominal: preset,
            display: capture.display.id,
            lan: options.lan,
            publisher,
            log,
            metrics,
            target: capture.display.target,
            audio_source,
            nick: options.nick.clone(),
            adaptive,
            app_audio: None,
            _capture: None,
            started: Instant::now(),
            last_keyframe: Instant::now(),
            request_keyframe,
            preview,
        };
        if let Err(error) = broadcast.pipeline.set_state(gst::State::Playing) {
            match broadcast.media_error_with_source() {
                Some((msg, true)) => return Err(anyhow!(AudioStartupError(msg))),
                Some((msg, false)) => return Err(anyhow!(msg)),
                None => return Err(anyhow!(error.to_string())),
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(audio) = audio.filter(|_| !matches!(capture.display.target, Target::Test)) {
            broadcast.app_audio =
                audio::AppCapture::start(audio, &broadcast.pipeline, broadcast.log.clone())?;
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut ready = (false, false);
        while Instant::now() < deadline {
            if let Some((error, is_audio)) = broadcast.media_error_with_source() {
                if is_audio {
                    return Err(anyhow!(AudioStartupError(error)));
                }
                bail!("{error}");
            }
            ready = broadcast.metrics.started();
            if ready.0 && (ready.1 || audio.is_none()) {
                #[cfg(windows)]
                if let Some(audio) =
                    audio.filter(|_| !matches!(capture.display.target, Target::Test))
                {
                    broadcast.app_audio = audio::AppCapture::start(
                        audio,
                        &broadcast.pipeline,
                        broadcast.log.clone(),
                    )?;
                }
                for (event, name) in [("vídeo", "capture_video"), ("áudio", "capture_audio")] {
                    if let Some(caps) = broadcast
                        .pipeline
                        .by_name(name)
                        .and_then(|element| element.static_pad("src"))
                        .and_then(|pad| pad.current_caps())
                    {
                        broadcast
                            .log
                            .info(event, format_args!("Formato negociado · {caps}"));
                    }
                }
                return Ok(broadcast);
            }
            thread::sleep(Duration::from_millis(20));
        }
        if !ready.0 {
            #[cfg(windows)]
            if matches!(broadcast.target, Target::Windows { window: true, .. }) {
                bail!(
                    "A captura da janela não recebeu o primeiro quadro. Restaure a janela e confira se o Windows ou o aplicativo permite capturá-la."
                );
            }
            bail!(
                "A fonte de vídeo ({}) não entregou o primeiro quadro. Confira o seletor do sistema e se a tela está ativa.",
                broadcast.target.name()
            );
        }
        return Err(anyhow!(AudioStartupError(format!(
            "A fonte de áudio ({audio_source}) não entregou amostras. Confira se a fonte selecionada está disponível."
        ))));
    }

    pub fn media_error(&mut self) -> Option<String> {
        self.media_error_with_source().map(|(msg, _)| msg)
    }

    fn media_error_with_source(&mut self) -> Option<(String, bool)> {
        for message in self.pipeline.bus()?.iter() {
            use gst::MessageView;
            match message.view() {
                MessageView::Error(error) => {
                    let gst_error = error.error();
                    let src_name = error.src().map(|src| src.name());
                    let is_audio = src_name.as_deref().is_some_and(|name| {
                        name == "capture_audio"
                            || name.starts_with("capture_audio_")
                            || name == "audio_pcm"
                            || name == "audio_moq"
                    });
                    let label = match src_name.as_deref() {
                        Some("capture_video") => self.target.name(),
                        Some("capture_audio") => self.audio_source,
                        _ => "pipeline",
                    };
                    let domain = gst_error.domain();
                    self.log.warn(
                        "gstreamer",
                        format_args!(
                            "{label} · {gst_error} · domínio={domain:?} recurso={:?} fluxo={:?}",
                            gst_error.kind::<gst::ResourceError>(),
                            gst_error.kind::<gst::StreamError>()
                        ),
                    );
                    if let Some(debug) = error.debug() {
                        // These messages are from local media sources. Peer errors stay above.
                        self.log.warn(
                            "gstreamer",
                            debug
                                .split_whitespace()
                                .collect::<Vec<_>>()
                                .join(" ")
                                .chars()
                                .take(450)
                                .collect::<String>(),
                        );
                    }
                    return Some((format!("Falha na captura ({label}) · {gst_error}"), is_audio));
                }
                MessageView::Warning(warning) => {
                    let source = warning.src().map(|src| src.name()).unwrap_or_default();
                    let err = warning.error();
                    self.log.warn(
                        "gstreamer",
                        format_args!("Aviso do pipeline ({source}) · {err} ({:?})", err.domain()),
                    );
                }
                MessageView::Eos(..) => {
                    return Some(("A captura de tela ou áudio foi encerrada.".into(), false));
                }
                _ => {}
            }
        }
        None
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn log_failure(&self, error: &str) {
        self.log.warn("captura", error);
    }

    pub fn viewer_count(&self) -> usize {
        self.publisher
            .peers_snapshot()
            .iter()
            .filter(|peer| {
                matches!(
                    peer.conn_state(),
                    moq::ConnState::Connected | moq::ConnState::Connecting
                )
            })
            .count()
    }

    pub fn monitor(&mut self, total_viewers: usize) {
        self.metrics.poll(self.preset.fps, &self.log);
        self.follow_viewers();
        {
            let adaptive = &mut self.adaptive;
            let snapshot = self.publisher.peers_snapshot();
            let mut viewers = 0;
            let mut connected_peers = 0;
            let mut congested_peers = 0;
            let mut losses = Vec::new();
            let mut rtts = Vec::new();
            for peer in snapshot.iter().filter(|peer| {
                matches!(
                    peer.conn_state(),
                    moq::ConnState::Connected | moq::ConnState::Connecting
                )
            }) {
                viewers += 1;
                if peer.conn_state() != moq::ConnState::Connected {
                    continue;
                }
                connected_peers += 1;
                if let Ok(t) = peer.telemetry.try_lock() {
                    if t.is_locally_congested() {
                        congested_peers += 1;
                    }
                    let fresh = t
                        .sampled_at
                        .is_some_and(|time| time.elapsed() < Duration::from_secs(9));
                    if fresh {
                        if let Some(loss) = t.loss_frac {
                            losses.push(loss);
                        }
                        if let Some(rtt) = t.rtt_ms {
                            rtts.push(rtt);
                        }
                    }
                }
            }
            let congested = connected_peers > 0 && congested_peers >= (connected_peers / 2) + 1;
            let keyframe_interval = if losses.iter().any(|&l| l >= 0.01) {
                Duration::from_secs(2)
            } else {
                Duration::from_secs(4)
            };
            if viewers > 0 && self.last_keyframe.elapsed() >= keyframe_interval {
                (self.request_keyframe)();
                self.last_keyframe = Instant::now();
            }
            let loss = janjinha_core::delivery::broadcast_loss(losses);
            let max_rtt = aggregate_peer_metric(rtts);
            let idle_source = self
                .metrics
                .latest
                .is_some_and(|sample| sample.capture_fps < 4 && sample.encoded_fps <= sample.capture_fps);
            let encoded_fps = if idle_source {
                None
            } else {
                self.metrics.latest.map(|sample| sample.encoded_fps)
            };
            let target_fps = self.preset.fps;
            let fps_floor = (target_fps * 2) / 3;
            let slow = self.metrics.latest.is_some_and(|sample| {
                sample.encoded_fps < fps_floor
                    && (sample.capture_fps >= fps_floor
                        || (sample.capture_fps >= 8
                            && sample.encoded_fps * 5 < sample.capture_fps * 4))
            });
            if let Some(change) = adaptive.adjust_pcc(
                Instant::now(),
                quality::Signals {
                    viewers,
                    total_viewers: total_viewers.max(viewers),
                    loss_rate: loss,
                    rtt_ms: max_rtt,
                    congested,
                    below_fps_floor: slow,
                    capture_fps: self.metrics.latest.map(|sample| sample.capture_fps),
                    encoded_fps,
                    target_fps,
                },
            ) {
                let prev_kbps = self.preset.kbps;
                let (old_w, old_h, old_fps) = (self.preset.width, self.preset.height, self.preset.fps);
                if let Some(encoder) = self.pipeline.by_name("video_encoder") {
                    self.codec.set_bitrate(&encoder, change.kbps);
                }
                self.log.info(
                    "pcc",
                    format_args!(
                        "alvo: {prev_kbps}->{} kb/s · motivo={} · sinais={{rtt={max_rtt:?}, gradient={:.2}, loss={loss:?}, congested={congested}, fps={encoded_fps:?}/{target_fps}}}",
                        change.kbps,
                        change.reason,
                        adaptive.last_rtt_gradient(),
                    ),
                );
                let profile = adaptive.profile(self.nominal);
                if let Some(size) = self.pipeline.by_name("main_size")
                    && (self.preset.width, self.preset.height, self.preset.fps)
                        != (profile.width, profile.height, profile.fps)
                {
                    if (self.preset.width, self.preset.height) != (profile.width, profile.height) {
                        let old_caps = size.property::<gst::Caps>("caps");
                        let mut caps = old_caps.clone();
                        if let Some(raw) = caps.make_mut().structure_mut(0) {
                            raw.set("width", profile.width as i32);
                            raw.set("height", profile.height as i32);
                        }
                        size.set_property("caps", caps);
                    }
                    if self.preset.fps != profile.fps
                        && let Ok(mut limiter) = self.rate_limit.lock()
                    {
                        *limiter = Some(FrameRate::new(profile.fps));
                    }
                    self.preset = profile;
                    self.log.info(
                        "vídeo",
                        format_args!(
                            "resolução: {old_w}×{old_h}->{w}×{h} · fps: {old_fps}->{fps} · motivo={}",
                            change.reason,
                            w = self.preset.width,
                            h = self.preset.height,
                            fps = self.preset.fps,
                        ),
                    );
                }
                self.preset.kbps = change.kbps;
                self.publisher
                    .update_meta(self.preset.width, self.preset.height, self.preset.fps);
                self.log.info(
                    "desempenho",
                    format_args!(
                        "Vídeo={}×{} a {} fps · alvo={} kb/s · espectadores={viewers} · {}",
                        self.preset.width,
                        self.preset.height,
                        self.preset.fps,
                        change.kbps,
                        change.reason,
                    ),
                );
            }
        }
    }

    /// Moves the broadcast to the most efficient codec every connected
    /// viewer decodes (`CodecSwitch`), changing the encoder while it runs.
    fn follow_viewers(&mut self) {
        let viewers: Vec<Vec<VideoFormat>> = self
            .publisher
            .peers_snapshot()
            .iter()
            .filter(|peer| peer.conn_state() == moq::ConnState::Connected)
            .map(|peer| peer.decodable())
            .collect();
        let Some(codec) = self.switch.decide(
            Instant::now(),
            viewers.iter().map(|decodes| Some(decodes.as_slice())),
        ) else {
            return;
        };
        let previous = self.codec;
        match self.swap_to(codec) {
            Ok(()) => {
                self.switch.switched(codec);
                self.log.info(
                    "vídeo",
                    format_args!(
                        "codec: {}->{} · espectadores={}",
                        previous.label(),
                        codec.label(),
                        viewers.len()
                    ),
                );
            }
            Err(error) => {
                self.switch.failed(codec);
                self.name_offered_codec();
                self.log.warn(
                    "vídeo",
                    format_args!("Não foi possível trocar para {} · {error:#}", codec.label()),
                );
            }
        }
    }

    /// Replaces the running encoder with one for `codec`, at the current
    /// resolution, frame rate and bitrate.
    fn swap_to(&mut self, codec: Codec) -> Result<()> {
        let encoders = if codec.is_gpu() {
            hardware_encoders(codec.format(), self.preset)
        } else {
            vec![encoder_pipeline(codec, self.preset, self.threads)?]
        };
        let mut failure = None;
        for encoder in encoders {
            match swap_encoder(&self.pipeline, codec, self.d3d_capture, &encoder) {
                Ok(()) => {
                    self.codec = codec;
                    self.adaptive.set_format(codec.format());
                    return Ok(());
                }
                Err(error) => failure = Some(error),
            }
        }
        Err(failure.unwrap_or_else(|| anyhow!("Codificador {} indisponível.", codec.label())))
    }

    /// Names in new invites the codec a viewer that does not say what it
    /// decodes can be given (`CodecSwitch::offered`).
    fn name_offered_codec(&self) {
        if let Some(codec) = self.switch.offered() {
            self.publisher.set_codec(codec.codec_name());
        }
    }

    pub fn status(&self) -> BroadcastStatus {
        let peers = self
            .publisher
            .peers_snapshot()
            .into_iter()
            .map(|peer| {
                let mut net = metrics::Network::default();
                if let Ok(t) = peer.telemetry.try_lock() {
                    net.sampled_at = t.sampled_at;
                    net.kbps = t.kbps;
                    net.video.bytes = Some(t.acked_bytes);
                    net.video.packets = Some(t.acked_frames);
                    net.video.lost_packets = Some(t.dropped_groups as i64);
                    net.video.fraction_lost = t.loss_frac;
                    net.video.rtt_ms = t.rtt_ms;
                }
                PeerStatus {
                    id: peer.id,
                    state: peer.conn_state().label(),
                    invite: None,
                    network: net,
                    nick: peer.nick.lock().ok().and_then(|n| n.clone()),
                }
            })
            .collect();
        BroadcastStatus {
            id: self.id,
            title: self.title.clone(),
            revision: self.setup.revision,
            codec: self.codec.label(),
            display: self.display,
            preset: self.preset,
            peers,
            source: self.target.name(),
            audio_source: self.audio_source,
            audio_enabled: self.audio.is_some(),
            metrics: self.metrics.latest,
            nick: self.nick.clone(),
            target_kbps: self.adaptive.target_kbps,
            automatic: self.adaptive.network,
            source_size: self
                .metrics
                .source_size()
                .unwrap_or((self.preset.width, self.preset.height)),
            preview: self.preview.clone(),
        }
    }

    pub fn replacement(&self) -> Result<(BroadcastOptions, CaptureSource, Option<audio::Source>)> {
        let mut options = self.setup.clone();
        options.revision += 1;
        options.preview = self.preview.enabled();
        let capture = self._capture.as_ref().context("A captura terminou.")?;
        Ok((options, capture.source(), self.captured_audio.clone()))
    }

    pub fn update_bitrate(&mut self, requested: Preset, quality: Quality) -> Result<bool> {
        if (
            self.requested.width,
            self.requested.height,
            self.requested.fps,
        ) != (requested.width, requested.height, requested.fps)
            || self.preset.width != self.nominal.width
            || self.preset.height != self.nominal.height
            || self.preset.fps != self.nominal.fps
        {
            return Ok(false);
        }
        let encoder = self
            .pipeline
            .by_name("video_encoder")
            .context("Codificador indisponível.")?;
        self.codec.set_bitrate(&encoder, requested.kbps);
        self.requested = requested;
        self.preset.kbps = requested.kbps;
        self.nominal.kbps = requested.kbps;
        self.setup.quality = quality;
        self.adaptive = Adaptive::new(quality, requested.kbps, Instant::now());
        self.adaptive.set_format(self.codec.format());
        self.log.info(
            "desempenho",
            format_args!(
                "Bitrate alterado ao vivo · alvo={} kb/s · automático={}",
                requested.kbps, self.adaptive.network
            ),
        );
        Ok(true)
    }

    pub fn invite(&mut self) -> Result<(Uuid, String)> {
        let offer = self.publisher.create_invite(MAX_PEERS)?;
        let id = offer.token;
        let code = Signal {
            id,
            kind: Kind::Offer,
            sdp: serde_json::to_string(&offer)?,
            lan: self.lan,
            nick: Some(self.nick.clone()),
            title: Some(self.title.clone()),
        }
        .encode()?;
        Ok((id, code))
    }

    pub fn answer(&mut self, answer: Signal) -> Result<()> {
        let parsed: moq::MoqAnswer =
            serde_json::from_str(&answer.sdp).context("Resposta MoQ inválida.")?;
        let peers = self.publisher.peers_snapshot();
        let peer = peers
            .iter()
            .find(|peer| peer.token == answer.id || peer.id == parsed.viewer_id)
            .context("A resposta é de outro convite ou o convite expirou.")?;
        if let Some(nick) = answer.nick {
            *peer.nick.lock().unwrap() = Some(nick);
        }
        Ok(())
    }

    pub fn remove(&mut self, id: Uuid) {
        self.publisher.remove_peer(id);
    }
}

impl Drop for Broadcast {
    fn drop(&mut self) {
        drop(self.app_audio.take());
        let _ = self.pipeline.set_state(gst::State::Null);
        let _ = self.pipeline.state(Some(gst::ClockTime::from_seconds(2)));
        if self._capture.is_some() {
            self.log.info(
                "captura",
                format_args!(
                    "Captura encerrada após {} s",
                    self.started.elapsed().as_secs()
                ),
            );
        }
    }
}

/// Threads a software encoder of this broadcast may use.
fn encoder_threads(options: &BroadcastOptions) -> usize {
    (thread::available_parallelism().map_or(2, usize::from) / options.parallel).max(1)
}

/// The encoders this machine offers, as `codec::candidates` takes them. The
/// broadcast and the startup benchmark both ask here, so the benchmark
/// measures the codec the broadcast starts with.
fn available_encoders(hardware: bool) -> Encoders {
    let gpu = |format| hardware && !hardware_encoders(format, PRESETS[1]).is_empty();
    Encoders {
        gpu: gpu(VideoFormat::H264),
        gpu_h265: gpu(VideoFormat::H265),
        gpu_av1: gpu(VideoFormat::Av1),
        openh264: gst::ElementFactory::find("openh264enc").is_some(),
    }
}

fn fit(mut preset: Preset, width: u32, height: u32) -> Preset {
    if width > 1 && height > 1 {
        let scale = (f64::from(preset.width) / f64::from(width))
            .min(f64::from(preset.height) / f64::from(height))
            .min(1.0);
        preset.width = ((f64::from(width) * scale) as u32 & !1).max(2);
        preset.height = ((f64::from(height) * scale) as u32 & !1).max(2);
    }
    preset
}

/// Scaling and encoding of the captured frames, up to the encoded stream:
/// the `main_size` capsfilter the ladder resizes, then `encoder`.
fn encode_branch(codec: Codec, preset: Preset, d3d_capture: bool, encoder: &str) -> String {
    let scaler = if d3d_capture {
        "d3d11convert"
    } else {
        "videoconvertscale"
    };
    format!(
        "{scaler} ! capsfilter name=main_size caps={} ! {}{encoder}",
        main_caps(preset, d3d_capture),
        encoder_input(codec, d3d_capture),
    )
}

/// What the scaled frames go through before the encoder of `codec`: a
/// hardware encoder takes the D3D11 capture in GPU memory (`d3d11download`
/// passes it through), a software one in system memory.
fn encoder_input(codec: Codec, d3d_capture: bool) -> &'static str {
    if !d3d_capture {
        ""
    } else if codec.is_gpu() {
        "d3d11download ! "
    } else {
        "d3d11download ! videoconvert ! video/x-raw,format=I420 ! "
    }
}

/// Replaces the running encoder, everything between the `main_size`
/// capsfilter and the `video` tee, with `encoder` for `codec`, without
/// stopping the stream. The scaled frames wait while the encoders change
/// (the encoder queue upstream drops what piles up): a frame reaching the
/// running encoder while it shuts down would get FLUSHING back, and a live
/// source pauses for good on FLUSHING, without an error. A new encoder
/// starts with a keyframe. It is started before the running one is touched,
/// so one that cannot start (a GPU out of encoder sessions) leaves the
/// stream as it was.
fn swap_encoder(
    pipeline: &gst::Pipeline,
    codec: Codec,
    d3d_capture: bool,
    encoder: &str,
) -> Result<()> {
    let chain = gst::parse::bin_from_description(
        &format!("{}{encoder}", encoder_input(codec, d3d_capture)),
        true,
    )
    .with_context(|| format!("Falha ao preparar o codificador {}.", codec.label()))?;
    if let Err(error) = chain.set_state(gst::State::Playing) {
        let _ = chain.set_state(gst::State::Null);
        return Err(error).with_context(|| format!("O codificador {} não iniciou.", codec.label()));
    }
    let scaled = pipeline
        .by_name("main_size")
        .and_then(|size| size.static_pad("src"))
        .context("Saída do redimensionamento indisponível.")?;
    let encoded = pipeline
        .by_name("video")
        .and_then(|tee| tee.static_pad("sink"))
        .context("Vídeo indisponível.")?;
    let mut running = Vec::new();
    let mut next = scaled.peer();
    while let Some(pad) = next.filter(|pad| *pad != encoded) {
        let element = pad
            .parent_element()
            .context("Codificador em uso indisponível.")?;
        next = element.static_pad("src").and_then(|src| src.peer());
        running.push(element);
    }
    // Hold every frame from now on, then wait for the one already on its
    // way into the running encoder, if any: an idle probe fires at once on
    // an idle pad, and a frame held by the block does not keep it busy.
    let hold = scaled
        .add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_, _| {
            gst::PadProbeReturn::Ok
        })
        .context("Falha ao pausar o codificador.")?;
    let (idle, stopped) = std::sync::mpsc::sync_channel(1);
    let _ = scaled.add_probe(gst::PadProbeType::IDLE, move |_, _| {
        let _ = idle.try_send(());
        gst::PadProbeReturn::Remove
    });
    let swapped = (|| -> Result<()> {
        stopped
            .recv_timeout(Duration::from_secs(2))
            .context("O codificador em uso não parou.")?;
        for element in &running {
            element.set_state(gst::State::Null)?;
        }
        pipeline.remove_many(&running)?;
        pipeline.add(&chain)?;
        scaled.link(
            &chain
                .static_pad("sink")
                .context("Entrada do codificador indisponível.")?,
        )?;
        chain
            .static_pad("src")
            .context("Saída do codificador indisponível.")?
            .link(&encoded)?;
        chain.sync_state_with_parent()?;
        Ok(())
    })();
    scaled.remove_probe(hold);
    swapped
}

/// The format of an encoded stream with `caps`.
fn wire_format(caps: &gst::CapsRef) -> Option<VideoFormat> {
    match caps.structure(0)?.name().as_str() {
        "video/x-h264" => Some(VideoFormat::H264),
        "video/x-h265" => Some(VideoFormat::H265),
        "video/x-av1" => Some(VideoFormat::Av1),
        "video/x-vp8" => Some(VideoFormat::Vp8),
        _ => None,
    }
}

fn main_caps(preset: Preset, d3d_capture: bool) -> String {
    let memory = if d3d_capture {
        "(memory:D3D11Memory),format=NV12"
    } else {
        ""
    };
    format!(
        "video/x-raw{memory},width={},height={},pixel-aspect-ratio=1/1",
        preset.width, preset.height
    )
}

fn vp8_encoder(preset: Preset, threads: usize) -> String {
    let threads = threads.clamp(1, 6);
    format!(
        "vp8enc name=video_encoder deadline=1 cpu-used={} threads={threads} target-bitrate={} end-usage=cbr lag-in-frames=0 keyframe-max-dist={} error-resilient=default",
        if cfg!(windows) || threads < 4 { 8 } else { 6 },
        preset.kbps * 1000,
        preset.fps,
    )
}

fn encoder_pipeline(codec: Codec, preset: Preset, threads: usize) -> Result<String> {
    match codec {
        Codec::Vp8 => Ok(vp8_encoder(preset, threads)),
        Codec::H264Gpu | Codec::H265Gpu | Codec::Av1Gpu => {
            hardware_encoders(codec.format(), preset)
                .into_iter()
                .next()
                .with_context(|| format!("Codificador {} indisponível.", codec.label()))
        }
        Codec::OpenH264 => {
            capture::require("openh264enc")?;
            Ok(format!(
                "openh264enc name=video_encoder usage-type=screen complexity=low rate-control=bitrate bitrate={} gop-size={} multi-thread={} ! \
                 h264parse config-interval=-1 ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au",
                preset.kbps * 1000,
                preset.fps,
                threads.clamp(1, 8),
            ))
        }
    }
}

/// What turns an encoder's output into the stream viewers receive: one
/// whole picture per buffer, with the stream headers repeated on every
/// keyframe so that a viewer can start at any group.
fn wire_tail(format: VideoFormat) -> &'static str {
    match format {
        VideoFormat::H264 => {
            "h264parse config-interval=-1 ! capsfilter caps=video/x-h264,stream-format=byte-stream,alignment=au"
        }
        VideoFormat::H265 => {
            "h265parse config-interval=-1 ! capsfilter caps=video/x-h265,stream-format=byte-stream,alignment=au"
        }
        VideoFormat::Av1 => {
            "av1parse ! capsfilter caps=video/x-av1,stream-format=obu-stream,alignment=tu"
        }
        VideoFormat::Vp8 => "capsfilter caps=video/x-vp8",
    }
}

/// Routes every keyframe request of a broadcast through its pacer. A request
/// made during the cooldown arms one timer that forces the keyframe when due,
/// unless the encoder emits one on its own first.
fn paced_keyframes(
    pacer: Arc<Mutex<KeyframePacer>>,
    force: Arc<dyn Fn() + Send + Sync>,
) -> Arc<dyn Fn() + Send + Sync> {
    Arc::new(move || {
        let Ok(request) = pacer.lock().map(|mut pacer| pacer.request(Instant::now())) else {
            return;
        };
        match request {
            KeyframeRequest::Force => force(),
            KeyframeRequest::Wait(delay) => {
                let (pacer, force) = (pacer.clone(), force.clone());
                let _ = thread::Builder::new()
                    .name("keyframe-pacer".into())
                    .spawn(move || {
                        thread::sleep(delay);
                        if pacer.lock().is_ok_and(|mut pacer| pacer.poll(Instant::now())) {
                            force();
                        }
                    });
            }
            KeyframeRequest::Pending => {}
        }
    })
}

pub(crate) fn is_video_keyframe(buffer: &gst::BufferRef) -> bool {
    // Note: h264parse with config-interval=-1 and alignment=au sets GST_BUFFER_FLAG_HEADER
    // on IDR Access Units because SPS/PPS headers are prepended into the same buffer.
    // Checking HEADER would falsely classify every H.264 keyframe as non-keyframe!
    buffer.size() > 0 && !buffer.flags().contains(gst::BufferFlags::DELTA_UNIT)
}

pub fn test_performance(encoder: VideoEncoder, hardware: bool) -> Result<Performance> {
    let threads = thread::available_parallelism().map_or(2, usize::from);
    // Measure the codec Broadcast::start will stream: the first that works.
    let mut failure = None;
    for codec in codec::candidates(encoder, available_encoders(hardware)) {
        match benchmark(codec, threads) {
            Ok(encoder_fps) => {
                return Ok(Performance {
                    upload_kbps: None,
                    threads,
                    encoder: codec.label().into(),
                    encoder_fps,
                });
            }
            Err(error) => failure = Some(error),
        }
    }
    Err(failure.unwrap_or_else(|| anyhow!("Nenhum codificador de vídeo disponível.")))
}

fn benchmark(codec: Codec, threads: usize) -> Result<u32> {
    let preset = PRESETS[1];
    if codec.is_gpu() {
        return hardware_encoders(codec.format(), preset)
            .into_iter()
            .find_map(|encoder| benchmark_encoder(codec, &encoder).ok())
            .context("Nenhum codificador de hardware completou o teste.");
    }
    benchmark_encoder(codec, &encoder_pipeline(codec, preset, threads)?)
}

fn benchmark_encoder(codec: Codec, encoder: &str) -> Result<u32> {
    let format = if codec.is_gpu() { "NV12" } else { "I420" };
    let description = format!(
        "videotestsrc num-buffers=90 pattern=ball ! \
        video/x-raw,format={format},width=1920,height=1080,framerate=60/1 ! {encoder} ! fakesink name=measurement sync=false"
    );
    let pipeline = gst::parse::launch(&description)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("Falha ao montar o teste de vídeo."))?;
    let bus = pipeline.bus().context("Teste de vídeo indisponível.")?;
    let frames = Arc::new(AtomicU32::new(0));
    let counter = frames.clone();
    pipeline
        .by_name("measurement")
        .and_then(|sink| sink.static_pad("sink"))
        .context("Medição de vídeo indisponível.")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            counter.fetch_add(1, Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        });
    let start = Instant::now();
    let result = pipeline
        .set_state(gst::State::Playing)
        .context("O codificador não iniciou.")
        .and_then(|_| {
            if let Some(message) = bus.timed_pop_filtered(
                gst::ClockTime::from_seconds(7),
                &[gst::MessageType::Error, gst::MessageType::Eos],
            ) {
                if let gst::MessageView::Error(error) = message.view() {
                    bail!("{}", error.error());
                }
            }
            Ok(())
        });
    let elapsed = start.elapsed().as_secs_f64().max(0.01);
    let _ = pipeline.set_state(gst::State::Null);
    result?;
    let count = frames.load(Ordering::Relaxed);
    ensure!(
        count > 0,
        "O codificador não produziu quadros durante o teste."
    );
    Ok((f64::from(count) / elapsed).round() as u32)
}

fn video_source(capture: &Capture, preset: Preset, codec: Codec) -> Result<String> {
    let Preset {
        width, height, fps, ..
    } = preset;
    let queue = "queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream";
    Ok(match capture.display.target {
        Target::Test => format!(
            "videotestsrc name=capture_video is-live=true pattern=ball ! video/x-raw,format=I420,width={width},height={height},framerate={fps}/1"
        ),
        Target::Camera { .. } => {
            let format = if codec.is_gpu() { "NV12" } else { "I420" };
            format!(
                "appsrc name=capture_video is-live=true format=time do-timestamp=true max-buffers=1 leaky-type=downstream ! \
                 {queue} ! videorate max-rate={fps} drop-only=true ! videoconvertscale add-borders=true ! \
                 video/x-raw,format={format},width={width},height={height},pixel-aspect-ratio=1/1"
            )
        }
        #[cfg(windows)]
        Target::Windows { handle, window } => {
            let target = if window {
                format!("capture-api=wgc window-handle={handle}")
            } else {
                format!("capture-api=dxgi monitor-handle={handle}")
            };
            format!(
                "d3d11screencapturesrc name=capture_video {target} show-cursor=true ! \
                 video/x-raw(memory:D3D11Memory),format=BGRA,framerate={fps}/1;video/x-raw(memory:D3D11Memory),format=BGRA ! {queue}"
            )
        }
        #[cfg(target_os = "linux")]
        Target::X11 { .. } | Target::X11Window { .. } | Target::Wayland => {
            let source = capture.linux_video()?;
            let raw_caps = if capture.display.target.uses_picker() {
                "video/x-raw".into()
            } else {
                format!("video/x-raw,framerate={fps}/1")
            };
            let format = if codec.is_gpu() { "NV12" } else { "I420" };
            format!(
                "{source} name=capture_video ! {raw_caps} ! {queue} ! \
                videoconvertscale add-borders=true ! video/x-raw,format={format},width={width},height={height},pixel-aspect-ratio=1/1"
            )
        }
    })
}

/// The VA-API encoder for `format`, if this machine has one.
#[cfg(target_os = "linux")]
fn hardware_encoders(format: VideoFormat, preset: Preset) -> Vec<String> {
    let factories: &[&str] = match format {
        VideoFormat::H264 => &["vah264enc", "vah264lpenc"],
        VideoFormat::H265 => &["vah265enc", "vah265lpenc"],
        VideoFormat::Av1 => &["vaav1enc"],
        VideoFormat::Vp8 => &[],
    };
    let Some((factory, encoder)) = factories.iter().find_map(|&name| {
        Some((
            name,
            gst::ElementFactory::find(name)?.create().build().ok()?,
        ))
    }) else {
        return Vec::new();
    };
    let mut settings = format!("bitrate={}", preset.kbps);
    for (property, value) in [
        ("max-bitrate", preset.kbps.to_string()),
        ("key-int-max", preset.fps.to_string()),
        ("b-frames", "0".into()),
        ("rate-control", "cbr".into()),
    ] {
        if encoder.has_property(property) {
            settings.push_str(&format!(" {property}={value}"));
        }
    }
    let tail = match format {
        VideoFormat::H264 => {
            "h264parse config-interval=-1 ! capsfilter caps=video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au"
        }
        _ => wire_tail(format),
    };
    vec![format!("{factory} name=video_encoder {settings} ! {tail}")]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// Whether the element that starts `encoder` (a pipeline fragment such as
    /// `amfh264enc name=video_encoder ...`) accepts frames in D3D11 GPU memory.
    /// Media Foundation encoders register per device, and only D3D11-aware
    /// ones do.
    #[cfg(windows)]
    fn encoder_takes_d3d11_memory(encoder: &str) -> bool {
        let Some(factory) = encoder
            .split_whitespace()
            .next()
            .and_then(gst::ElementFactory::find)
        else {
            return false;
        };
        factory.static_pad_templates().iter().any(|template| {
            template.direction() == gst::PadDirection::Sink
                && template
                    .caps()
                    .iter_with_features()
                    .any(|(_, features)| features.contains("memory:D3D11Memory"))
        })
    }

    /// The D3D11 capture must reach a D3D11-aware hardware encoder without a
    /// CPU round trip: `d3d11download` passes GPU memory through when the
    /// encoder takes it, and a `videoconvert` or a fixed system-memory caps
    /// in this branch would silently add a GPU -> CPU -> GPU copy per frame.
    #[cfg(windows)]
    #[test]
    fn a_d3d11_capture_reaches_the_gpu_encoder_without_a_cpu_copy() -> Result<()> {
        gst::init()?;
        if gst::ElementFactory::find("d3d11testsrc").is_none() {
            eprintln!("skipping: d3d11testsrc unavailable");
            return Ok(());
        }
        for codec in [Codec::H264Gpu, Codec::H265Gpu, Codec::Av1Gpu] {
            let encoders: Vec<String> = hardware_encoders(codec.format(), PRESETS[0])
                .into_iter()
                .filter(|encoder| encoder_takes_d3d11_memory(encoder))
                .collect();
            if encoders.is_empty() {
                eprintln!(
                    "skipping {}: no hardware encoder takes D3D11 memory",
                    codec.label()
                );
            }
            for encoder in encoders {
                let input = encoder_input(codec, &encoder).with_context(|| encoder.clone())?;
                assert!(
                    input
                        .features(0)
                        .is_some_and(|features| features.contains("memory:D3D11Memory")),
                    "{encoder}: encoder input left the GPU: {input}"
                );
            }
        }
        Ok(())
    }

    /// The caps an encoder gets from a D3D11 capture through the
    /// broadcast's encoder branch.
    #[cfg(windows)]
    fn encoder_input(codec: Codec, encoder: &str) -> Result<gst::Caps> {
        let pipeline = gst::parse::launch(&format!(
            "d3d11testsrc num-buffers=30 ! \
             video/x-raw(memory:D3D11Memory),format=BGRA,width=1920,height=1080,framerate=30/1 ! \
             {} ! fakesink",
            encode_branch(codec, PRESETS[0], true, encoder),
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;
        pipeline.set_state(gst::State::Playing)?;
        let bus = pipeline.bus().context("bus")?;
        let msg = bus
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(20),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .context("encoding did not finish")?;
        let input = pipeline
            .by_name("video_encoder")
            .and_then(|encoder| encoder.static_pad("sink"))
            .and_then(|pad| pad.current_caps());
        pipeline.set_state(gst::State::Null)?;
        if let gst::MessageView::Error(err) = msg.view() {
            bail!("pipeline failed: {}", err.error());
        }
        input.context("encoder input caps")
    }

    /// Whether a test can feed an encoder branch from GPU memory, as the
    /// Windows screen capture does.
    fn d3d11_test_source() -> bool {
        cfg!(windows) && gst::ElementFactory::find("d3d11testsrc").is_some()
    }

    /// Four seconds of test pattern through the broadcast's encoder branch,
    /// as the frames a viewer receives: one encoded picture per buffer.
    pub(crate) fn encoded_frames(
        encoder: &TestEncoder,
        preset: Preset,
    ) -> Result<Vec<gst::Buffer>> {
        let Preset {
            width, height, fps, ..
        } = preset;
        let frames = fps * 4;
        let source = if encoder.d3d {
            format!(
                "d3d11testsrc num-buffers={frames} pattern=snow ! \
                 video/x-raw(memory:D3D11Memory),format=BGRA,width={width},height={height},framerate={fps}/1"
            )
        } else {
            format!(
                "videotestsrc num-buffers={frames} pattern=ball ! \
                 video/x-raw,width={width},height={height},framerate={fps}/1"
            )
        };
        let pipeline = gst::parse::launch(&format!(
            "{source} ! {} ! fakesink name=wire sync=false",
            encode_branch(encoder.codec, preset, encoder.d3d, &encoder.pipeline),
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;
        let collected = Arc::new(Mutex::new(Vec::new()));
        let sink = collected.clone();
        pipeline
            .by_name("wire")
            .and_then(|wire| wire.static_pad("sink"))
            .context("wire sink")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(buffer) = info.buffer() {
                    sink.lock().unwrap().push(buffer.clone());
                }
                gst::PadProbeReturn::Ok
            });
        run_to_end(&pipeline)?;
        Ok(std::mem::take(&mut *collected.lock().unwrap()))
    }

    /// Pictures the viewer's decoder for `format` makes of `frames`.
    fn decoded_pictures(
        format: VideoFormat,
        preset: Preset,
        frames: &[gst::Buffer],
    ) -> Result<u32> {
        let (decode, _, caps) = crate::viewer::video_decoder(
            format,
            preset.width as i32,
            preset.height as i32,
            preset.fps as i32,
        )?;
        let pipeline = gst::parse::launch(&format!(
            "appsrc name=wire format=time ! {decode} ! fakesink name=pictures sync=false"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow!("not a pipeline"))?;
        let wire = pipeline
            .by_name("wire")
            .and_downcast::<gst_app::AppSrc>()
            .context("appsrc")?;
        wire.set_caps(Some(&caps));
        let pictures = Arc::new(AtomicU32::new(0));
        let counter = pictures.clone();
        pipeline
            .by_name("pictures")
            .and_then(|sink| sink.static_pad("sink"))
            .context("pictures sink")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                counter.fetch_add(1, Ordering::Relaxed);
                gst::PadProbeReturn::Ok
            });
        pipeline.set_state(gst::State::Playing)?;
        for frame in frames {
            wire.push_buffer(frame.clone())?;
        }
        wire.end_of_stream()?;
        run_to_end(&pipeline)?;
        Ok(pictures.load(Ordering::Relaxed))
    }

    /// Plays `pipeline` until it ends; fails on an error or after 60 s.
    fn run_to_end(pipeline: &gst::Pipeline) -> Result<()> {
        pipeline.set_state(gst::State::Playing)?;
        let message = pipeline.bus().context("bus")?.timed_pop_filtered(
            gst::ClockTime::from_seconds(60),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null)?;
        match message.as_ref().map(|message| message.view()) {
            Some(gst::MessageView::Eos(_)) => Ok(()),
            Some(gst::MessageView::Error(error)) => {
                bail!("{}: {:?}", error.error(), error.debug())
            }
            _ => bail!("the pipeline did not finish"),
        }
    }

    /// A viewer that joins after the broadcast started gets the next group,
    /// which starts with a keyframe, and must decode from there: the stream
    /// headers have to come with every keyframe, and keyframes have to be
    /// told apart from the other frames (each starts a group).
    fn a_viewer_joining_mid_stream_decodes(
        format: VideoFormat,
        encoder: &TestEncoder,
    ) -> Result<()> {
        let preset = PRESETS[0];
        let frames = encoded_frames(encoder, preset)?;
        let keyframes: Vec<usize> = frames
            .iter()
            .enumerate()
            .filter(|(_, frame)| is_video_keyframe(frame))
            .map(|(index, _)| index)
            .collect();
        assert!(
            keyframes.len() >= 2 && keyframes.len() * 10 <= frames.len(),
            "{} keyframes in {} frames",
            keyframes.len(),
            frames.len()
        );
        let joined = &frames[keyframes[1]..];
        let pictures = decoded_pictures(format, preset, joined)?;
        assert!(
            pictures as usize * 10 >= joined.len() * 9,
            "the viewer decoded {pictures} of the {} frames after it joined",
            joined.len()
        );
        Ok(())
    }

    /// An encoder a test can run, as `encode_branch` takes it.
    pub(crate) struct TestEncoder {
        pub codec: Codec,
        pub pipeline: String,
        /// Fed from GPU memory, as the Windows screen capture feeds it.
        pub d3d: bool,
    }

    /// Encoders a test can run for `format`: this machine's hardware
    /// encoders, as a broadcast runs them (it falls back to the next one
    /// when one fails to start), then a software encoder. Few GPUs encode
    /// AV1, so SVT-AV1 stands in for them behind the same wire tail; x265
    /// sends the stream headers only once, as some hardware encoders may, so
    /// the wire tail has to repeat them. Both get the 8-bit 4:2:0 a broadcast
    /// sends.
    pub(crate) fn test_encoders(format: VideoFormat, preset: Preset) -> Vec<TestEncoder> {
        let (gpu, software) = match format {
            VideoFormat::H264 => (Codec::H264Gpu, Codec::OpenH264),
            VideoFormat::H265 => (Codec::H265Gpu, Codec::H265Gpu),
            VideoFormat::Av1 => (Codec::Av1Gpu, Codec::Av1Gpu),
            VideoFormat::Vp8 => (Codec::Vp8, Codec::Vp8),
        };
        let mut encoders: Vec<TestEncoder> = hardware_encoders(format, preset)
            .into_iter()
            .map(|pipeline| TestEncoder {
                codec: gpu,
                pipeline,
                d3d: d3d11_test_source(),
            })
            .collect();
        let have = |name| gst::ElementFactory::find(name).is_some();
        let software_encoder = match format {
            VideoFormat::H264 if have("openh264enc") => {
                encoder_pipeline(Codec::OpenH264, preset, 2).ok()
            }
            VideoFormat::Vp8 if have("vp8enc") => Some(vp8_encoder(preset, 2)),
            VideoFormat::H265 if have("x265enc") => Some(format!(
                "capsfilter caps=video/x-raw,format=I420 ! x265enc name=video_encoder speed-preset=ultrafast tune=zerolatency bitrate={} key-int-max={} ! {}",
                preset.kbps,
                preset.fps,
                wire_tail(format),
            )),
            VideoFormat::Av1 if have("svtav1enc") => Some(format!(
                "capsfilter caps=video/x-raw,format=I420 ! svtav1enc name=video_encoder preset=12 target-bitrate={} intra-period-length={} ! {}",
                preset.kbps,
                preset.fps - 1,
                wire_tail(format),
            )),
            _ => None,
        };
        encoders.extend(software_encoder.map(|pipeline| TestEncoder {
            codec: software,
            pipeline,
            d3d: false,
        }));
        encoders
    }

    /// A live pipeline encoding with `encoder` as a broadcast does, from the
    /// scaler to the `video` tee, recording each encoded frame's format and
    /// whether it is a keyframe.
    struct LiveEncoding {
        pipeline: gst::Pipeline,
        frames: Arc<Mutex<Vec<(Option<VideoFormat>, bool)>>>,
    }

    impl LiveEncoding {
        fn start(encoder: &TestEncoder, preset: Preset) -> Result<Self> {
            let Preset {
                width, height, fps, ..
            } = preset;
            let source = if encoder.d3d {
                format!(
                    "d3d11testsrc is-live=true pattern=snow ! \
                     video/x-raw(memory:D3D11Memory),format=BGRA,width={width},height={height},framerate={fps}/1"
                )
            } else {
                format!(
                    "videotestsrc is-live=true pattern=ball ! \
                     video/x-raw,width={width},height={height},framerate={fps}/1"
                )
            };
            let pipeline = gst::parse::launch(&format!(
                "{source} ! {} ! tee name=video ! appsink name=wire sync=false",
                encode_branch(encoder.codec, preset, encoder.d3d, &encoder.pipeline),
            ))?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("not a pipeline"))?;
            let frames = Arc::new(Mutex::new(Vec::new()));
            let collected = frames.clone();
            pipeline
                .by_name("wire")
                .and_downcast::<gst_app::AppSink>()
                .context("appsink")?
                .set_callbacks(
                    gst_app::AppSinkCallbacks::builder()
                        .new_sample(move |sink| {
                            let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                            let format = sample.caps().and_then(wire_format);
                            let keyframe = sample.buffer().is_some_and(is_video_keyframe);
                            collected.lock().unwrap().push((format, keyframe));
                            Ok(gst::FlowSuccess::Ok)
                        })
                        .build(),
                );
            pipeline.set_state(gst::State::Playing)?;
            Ok(Self { pipeline, frames })
        }

        fn count(&self, format: VideoFormat) -> usize {
            self.frames
                .lock()
                .unwrap()
                .iter()
                .filter(|(got, _)| *got == Some(format))
                .count()
        }

        /// Waits up to 10 s for `wanted` frames of `format`.
        fn wait_for(&self, format: VideoFormat, wanted: usize) {
            let deadline = Instant::now() + Duration::from_secs(10);
            while self.count(format) < wanted && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }

        /// Stops the pipeline; fails if it posted an error.
        fn stop(&self) -> Result<()> {
            let error = self
                .pipeline
                .bus()
                .context("bus")?
                .pop_filtered(&[gst::MessageType::Error]);
            self.pipeline.set_state(gst::State::Null)?;
            if let Some(gst::MessageView::Error(error)) =
                error.as_ref().map(|message| message.view())
            {
                bail!("{}: {:?}", error.error(), error.debug());
            }
            Ok(())
        }
    }

    /// A broadcast changes codec while it runs, when its viewers change: the
    /// encoder is replaced between the scaler and the `video` tee without
    /// stopping the stream, and the new format starts with a keyframe.
    #[test]
    fn the_encoder_changes_while_the_broadcast_runs() -> Result<()> {
        gst::init()?;
        let preset = PRESETS[0];
        let (Some(first), Some(second)) = (
            test_encoders(VideoFormat::H264, preset).into_iter().next(),
            test_encoders(VideoFormat::H265, preset)
                .into_iter()
                .find(|encoder| !d3d11_test_source() || encoder.d3d),
        ) else {
            eprintln!("skipping: no H.264 and H.265 encoders fed alike");
            return Ok(());
        };
        let live = LiveEncoding::start(&first, preset)?;
        live.wait_for(VideoFormat::H264, 30);
        let replaced = live.pipeline.by_name("video_encoder").context("encoder")?;
        let swapped = swap_encoder(&live.pipeline, second.codec, first.d3d, &second.pipeline);
        live.wait_for(VideoFormat::H265, 30);
        live.stop()?;
        swapped?;

        let frames = live.frames.lock().unwrap();
        let switch = frames
            .iter()
            .position(|(format, _)| *format == Some(VideoFormat::H265))
            .context("no H.265 frame after the switch")?;
        assert!(switch >= 30, "only {switch} H.264 frames before the switch");
        assert!(
            frames[switch].1,
            "the new encoder did not start with a keyframe"
        );
        let after = &frames[switch..];
        assert!(
            after
                .iter()
                .all(|(format, _)| *format == Some(VideoFormat::H265)),
            "an H.264 frame came after the switch"
        );
        assert!(
            after.len() >= 30,
            "only {} frames after the switch",
            after.len()
        );
        // A GPU allows few encoder sessions: the replaced one must end.
        assert_eq!(replaced.current_state(), gst::State::Null);
        Ok(())
    }

    /// Frames keep coming while the encoder is swapped again and again: a
    /// frame reaching the replaced encoder while it shuts down would get
    /// FLUSHING back, and a live source pauses for good on FLUSHING, without
    /// an error.
    #[test]
    fn the_stream_survives_repeated_encoder_swaps() -> Result<()> {
        gst::init()?;
        if gst::ElementFactory::find("vp8enc").is_none() {
            eprintln!("skipping: no vp8enc");
            return Ok(());
        }
        let preset = PRESETS[0];
        let encoder = vp8_encoder(preset, 2);
        let live = LiveEncoding::start(
            &TestEncoder {
                codec: Codec::Vp8,
                pipeline: encoder.clone(),
                d3d: false,
            },
            preset,
        )?;
        live.wait_for(VideoFormat::Vp8, 5);
        for swap in 1..=40 {
            let before = live.count(VideoFormat::Vp8);
            swap_encoder(&live.pipeline, Codec::Vp8, false, &encoder)?;
            live.wait_for(VideoFormat::Vp8, before + 5);
            let after = live.count(VideoFormat::Vp8) - before;
            ensure!(
                after >= 5,
                "the stream stopped at swap {swap}: {after} frames"
            );
        }
        live.stop()
    }

    /// An encoder that cannot start (a GPU out of encoder sessions) must not
    /// cost the stream its video: the running encoder stays.
    #[test]
    fn an_encoder_that_cannot_start_leaves_the_running_one_in_place() -> Result<()> {
        gst::init()?;
        let preset = PRESETS[0];
        let Some(first) = test_encoders(VideoFormat::H264, preset).into_iter().next() else {
            eprintln!("skipping: no H.264 encoder");
            return Ok(());
        };
        let live = LiveEncoding::start(&first, preset)?;
        live.wait_for(VideoFormat::H264, 30);
        // Fails to start: its file sink cannot open the file.
        let unstartable = format!(
            "identity name=video_encoder ! tee name=unopened ! queue ! \
             filesink location=janjinha-missing-{}/frames unopened. ! queue",
            Uuid::new_v4().simple()
        );
        let swapped = swap_encoder(&live.pipeline, Codec::H265Gpu, first.d3d, &unstartable);
        let before = live.count(VideoFormat::H264);
        live.wait_for(VideoFormat::H264, before + 30);
        live.stop()?;
        assert!(
            swapped.is_err(),
            "the swap claims an encoder that never started"
        );
        assert!(
            live.count(VideoFormat::H264) >= before + 30,
            "the stream stopped after a failed swap"
        );
        Ok(())
    }

    /// Runs `broadcast` and `viewer` until `done` with the number of
    /// pictures the viewer showed, for 10 s at most; returns that number.
    fn run_room(
        broadcast: &mut Broadcast,
        viewer: &mut crate::viewer::Viewer,
        done: impl Fn(u32) -> bool,
    ) -> Result<u32> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut pictures = 0;
        while Instant::now() < deadline && !done(pictures) {
            broadcast.monitor(1);
            viewer.poll()?;
            if viewer.frame()?.is_some() {
                pictures += 1;
            }
            thread::sleep(Duration::from_millis(10));
        }
        Ok(pictures)
    }

    /// A broadcast on a GPU runs the most efficient codec its viewers decode:
    /// a newer viewer, which decodes H.265, keeps it there; an older viewer,
    /// which decodes only the H.264 its invite named, moves it to H.264 at
    /// once, and both keep getting pictures.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_broadcast_runs_the_best_codec_its_viewers_decode() -> Result<()> {
        gst::init()?;
        let preset = PRESETS[0];
        if hardware_encoders(VideoFormat::H264, preset).is_empty()
            || hardware_encoders(VideoFormat::H265, preset).is_empty()
        {
            eprintln!("skipping: no H.264 and H.265 GPU encoders");
            return Ok(());
        }
        moq::init_runtime(tokio::runtime::Handle::current());
        let runtime = tokio::runtime::Handle::current();
        let log = Diagnostics::default();
        let display = crate::display::list(true).remove(0);
        let source = Capture::prepare(display, None, &log).await?;
        // Broadcast and Viewer block on the MoQ runtime (invariant 6).
        tokio::task::spawn_blocking(move || -> Result<()> {
            let mut broadcast = Broadcast::start(
                source,
                None,
                BroadcastOptions {
                    id: Uuid::new_v4(),
                    title: "Troca de codec".into(),
                    nick: "Transmissor".into(),
                    quality: Quality::Preset(preset),
                    performance: None,
                    lan: true,
                    hardware: true,
                    encoder: VideoEncoder::Automatic,
                    opus: Default::default(),
                    revision: 0,
                    preview: false,
                    parallel: 1,
                    camera_effects: Default::default(),
                },
                log.clone(),
            )?;
            let efficient = |codec| matches!(codec, Codec::H265Gpu | Codec::Av1Gpu);
            assert!(
                efficient(broadcast.codec),
                "started in {}",
                broadcast.codec.label()
            );

            let (_, invite) = broadcast.invite()?;
            // An invite waits for its friend to answer: nobody watches yet.
            for _ in 0..30 {
                broadcast.monitor(0);
                thread::sleep(Duration::from_millis(10));
            }
            assert!(
                efficient(broadcast.codec),
                "an unanswered invite moved the broadcast to {}",
                broadcast.codec.label()
            );
            let (mut newer, answer) = crate::viewer::Viewer::connect(
                Signal::decode(&invite, Kind::Offer)?,
                "Novo".into(),
                eframe::egui::Context::default(),
                log.clone(),
            )?;
            newer.set_visible(true);
            broadcast.answer(Signal::decode(&answer, Kind::Answer)?)?;
            let alone = run_room(&mut broadcast, &mut newer, |pictures| pictures >= 30)?;
            assert!(alone >= 30, "the newer viewer showed {alone} pictures");
            assert!(
                efficient(broadcast.codec),
                "a newer viewer moved the broadcast to {}",
                broadcast.codec.label()
            );

            let (_, invite) = broadcast.invite()?;
            let offer: moq::MoqOffer =
                serde_json::from_str(&Signal::decode(&invite, Kind::Offer)?.sdp)?;
            let older_frames = Arc::new(Mutex::new(Vec::new()));
            let older = runtime.spawn(moq::tests::watch_as_older_viewer(
                offer,
                older_frames.clone(),
            ));
            let together = run_room(&mut broadcast, &mut newer, |pictures| {
                pictures >= 30 && older_frames.lock().unwrap().len() >= 60
            })?;
            older.abort();
            assert_eq!(broadcast.codec, Codec::H264Gpu);
            assert!(
                together >= 30,
                "the newer viewer showed {together} pictures after the switch"
            );
            let mut frames = std::mem::take(&mut *older_frames.lock().unwrap());
            frames.sort_by_key(|frame| (frame.group, frame.object));
            ensure!(
                frames.len() >= 60,
                "the older viewer got {} frames",
                frames.len()
            );
            assert!(frames[0].keyframe, "the older viewer started on a delta");
            let buffers: Vec<gst::Buffer> = frames
                .iter()
                .map(|frame| gst::Buffer::from_slice(frame.payload.clone()))
                .collect();
            let pictures = decoded_pictures(VideoFormat::H264, broadcast.preset, &buffers)?;
            println!(
                "CODEC_SWITCH alone={alone} together={together} older_frames={} older_pictures={pictures}",
                frames.len()
            );
            assert!(
                pictures as usize * 10 >= frames.len() * 9,
                "the older viewer decoded {pictures} of {} frames",
                frames.len()
            );
            Ok(())
        })
        .await?
    }

    /// Runs the mid-stream join check for every encoder of `format`.
    fn every_encoder_lets_a_viewer_join_mid_stream(format: VideoFormat) -> Result<()> {
        gst::init()?;
        if crate::viewer::video_decoder(format, 1280, 720, 30).is_err() {
            eprintln!("skipping: no {} decoder", format.name());
            return Ok(());
        }
        let encoders = test_encoders(format, PRESETS[0]);
        if encoders.is_empty() {
            eprintln!("skipping: no {} encoder", format.name());
        }
        for encoder in encoders {
            a_viewer_joining_mid_stream_decodes(format, &encoder)
                .with_context(|| encoder.pipeline.clone())?;
        }
        Ok(())
    }

    #[test]
    fn a_viewer_joining_mid_stream_decodes_hevc_from_every_encoder() -> Result<()> {
        every_encoder_lets_a_viewer_join_mid_stream(VideoFormat::H265)
    }

    #[test]
    fn a_viewer_joining_mid_stream_decodes_av1_from_every_encoder() -> Result<()> {
        every_encoder_lets_a_viewer_join_mid_stream(VideoFormat::Av1)
    }

    #[test]
    fn automatic_benchmark_without_a_gpu_measures_the_codec_the_broadcast_streams() -> Result<()>
    {
        gst::init()?;
        if gst::ElementFactory::find("vp8enc").is_none() {
            eprintln!("skipping: no software encoder (vp8enc) installed");
            return Ok(());
        }
        // Broadcast::start streams OpenH264 in Automatic mode without a GPU
        // whenever it is installed, and VP8 otherwise.
        let streamed = if gst::ElementFactory::find("openh264enc").is_some() {
            Codec::OpenH264
        } else {
            Codec::Vp8
        };

        let report = test_performance(VideoEncoder::Automatic, false)?;

        assert_eq!(report.encoder, streamed.label());
        Ok(())
    }

    #[tokio::test]
    async fn h264parse_keyframes_flow_through_moq() -> Result<()> {
        gst::init()?;
        let encoder = if gst::ElementFactory::find("openh264enc").is_some() {
            "openh264enc name=video_encoder usage-type=screen gop-size=10"
        } else if gst::ElementFactory::find("x264enc").is_some() {
            "x264enc name=video_encoder tune=zerolatency speed-preset=ultrafast key-int-max=10"
        } else {
            eprintln!("skipping h264parse_keyframes_flow_through_moq: no H.264 encoder installed");
            return Ok(());
        };
        if gst::ElementFactory::find("h264parse").is_none() {
            eprintln!("skipping h264parse_keyframes_flow_through_moq: h264parse not installed");
            return Ok(());
        }

        moq::init_runtime(tokio::runtime::Handle::current());
        let log = Diagnostics::default();
        let stream_id = Uuid::new_v4();
        let log_pub = log.clone();
        let publisher = tokio::task::spawn_blocking(move || {
            moq::Publisher::start(
                stream_id,
                true,
                "H264".into(),
                320,
                240,
                30,
                false,
                log_pub,
                Arc::new(|| {}),
            )
        })
        .await??;
        let offer = publisher.create_invite(4)?;

        let rx_frames = Arc::new(AtomicU64::new(0));
        let rx_keyframes = Arc::new(AtomicU64::new(0));
        let rx_f = rx_frames.clone();
        let rx_k = rx_keyframes.clone();
        let _sub = moq::spawn_subscriber(
            offer,
            true,
            "test-viewer".into(),
            log,
            Default::default(),
            vec![VideoFormat::H264],
            moq::SubscriberCallbacks {
                on_video: Arc::new(move |_format, _pts, kf, _payload| {
                    rx_f.fetch_add(1, Relaxed);
                    if kf {
                        rx_k.fetch_add(1, Relaxed);
                    }
                }),
                on_audio: Arc::new(|_, _| {}),
            },
        )?;

        let wait = Instant::now();
        while !publisher
            .peers_snapshot()
            .iter()
            .any(|p| p.conn_state() == moq::ConnState::Connected)
        {
            ensure!(wait.elapsed() < Duration::from_secs(5), "Subscriber did not connect");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        let desc = format!(
            "videotestsrc is-live=true ! video/x-raw,format=I420,width=320,height=240,framerate=30/1 ! \
             {encoder} ! h264parse config-interval=-1 ! \
             video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au ! \
             appsink name=video_moq sync=false async=false"
        );
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .unwrap();
        let sink = pipeline
            .by_name("video_moq")
            .and_downcast::<gst_app::AppSink>()
            .unwrap();
        let pub_v = publisher.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |s| {
                    let Ok(sample) = s.pull_sample() else {
                        return Err(gst::FlowError::Error);
                    };
                    if let Some(buf) = sample.buffer() {
                        let pts = buf.pts().map_or(0, |t| t.mseconds());
                        let kf = is_video_keyframe(buf);
                        if let Ok(map) = buf.map_readable() {
                            pub_v.push_video(VideoFormat::H264, pts, kf, map.as_slice().to_vec());
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        pipeline.set_state(gst::State::Playing)?;
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let _ = pipeline.set_state(gst::State::Null);

        let got_frames = rx_frames.load(Relaxed);
        let got_kf = rx_keyframes.load(Relaxed);
        println!("H264_MOQ_TEST frames={got_frames} keyframes={got_kf}");
        assert!(got_kf >= 1, "Expected at least 1 H.264 keyframe over MoQ, got 0");
        assert!(got_frames >= 10, "Expected >=10 H.264 frames over MoQ, got {got_frames}");
        Ok(())
    }

    #[test]
    fn aggregate_peer_metric_ignores_single_outlier() {
        assert_eq!(aggregate_peer_metric(vec![]), None);
        assert_eq!(aggregate_peer_metric(vec![120.0]), Some(120.0));
        assert_eq!(aggregate_peer_metric(vec![80.0, 9000.0]), Some(80.0));
        assert_eq!(aggregate_peer_metric(vec![70.0, 90.0, 12_000.0]), Some(90.0));
    }
}

fn aggregate_peer_metric(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[(values.len() - 1) / 2])
}

#[derive(Debug)]
struct AudioStartupError(String);

impl std::fmt::Display for AudioStartupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for AudioStartupError {}

/// Hardware encoders for `format` on this machine, AMD AMF first, then
/// Media Foundation (NVIDIA and Intel).
#[cfg(windows)]
fn hardware_encoders(format: VideoFormat, preset: Preset) -> Vec<String> {
    let factories: &[&str] = match format {
        VideoFormat::H264 => &["amfh264enc", "mfh264enc"],
        VideoFormat::H265 => &["amfh265enc", "mfh265enc"],
        VideoFormat::Av1 => &["amfav1enc"],
        VideoFormat::Vp8 => &[],
    };
    let mut encoders = Vec::new();
    for &factory in factories {
        let Ok(encoder) = gst::ElementFactory::make(factory).build() else {
            continue;
        };
        let mut settings = format!("bitrate={}", preset.kbps);
        for (property, value) in [
            ("max-bitrate", preset.kbps.to_string()),
            ("usage", "ultra-low-latency".into()),
            ("low-latency", "true".into()),
            ("bframes", "0".into()),
            ("b-frames", "0".into()),
            ("cabac", "false".into()),
            ("gop-size", preset.fps.to_string()),
            ("rate-control", "cbr".into()),
            ("aud", "false".into()),
        ] {
            if encoder.has_property(property) {
                settings.push_str(&format!(" {property}={value}"));
            }
        }
        encoders.push(format!(
            "{factory} name=video_encoder {settings} ! {}",
            wire_tail(format)
        ));
    }
    encoders
}
