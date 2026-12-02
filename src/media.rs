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

use janjinha_core::codec::{self, Encoders, VideoCodec as Codec};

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
        let threads =
            (thread::available_parallelism().map_or(2, usize::from) / options.parallel).max(1);
        let candidates = codec::candidates(
            options.encoder,
            Encoders {
                gpu: !test && options.hardware && !hardware_encoders(PRESETS[1]).is_empty(),
                openh264: gst::ElementFactory::find("openh264enc").is_some(),
                ..Encoders::default()
            },
        );
        // Hardware H.264 first when offered; `codec` is the software fallback.
        let gpu = candidates.first() == Some(&Codec::H264Gpu);
        let codec = *candidates.last().context("Nenhum codificador de vídeo disponível.")?;
        let requested = |codec: Codec| {
            let measured = options
                .performance
                .as_ref()
                .filter(|report| report.encoder == codec.label())
                .map(|report| report.encoder_fps);
            let capacity = measured.unwrap_or_else(|| match codec {
                Codec::H264Gpu => 100,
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
        let camera_profile = preset(&capture, if gpu { Codec::H264Gpu } else { codec });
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
        let mut accelerated = None;
        if gpu {
            let profile = preset(&capture, Codec::H264Gpu);
            for encoder in hardware_encoders(profile) {
                let factory = encoder
                    .split_ascii_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                match open(&capture, Codec::H264Gpu, profile, Some(encoder)) {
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
        }
        let mut broadcast = match accelerated {
            Some(broadcast) => broadcast,
            None => open(&capture, codec, preset(&capture, codec), None)?,
        };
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

        let kf_video = video.clone();
        let kf_encoder = pipeline.by_name("video_encoder");
        let force_keyframe: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let ev = gst_video::UpstreamForceKeyUnitEvent::builder()
                .all_headers(true)
                .build();
            if let Some(enc) = kf_encoder.as_ref() {
                let _ = enc.send_event(ev.clone());
            }
            if let Some(pad) = kf_video.static_pad("sink") {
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
                        if let Some(buffer) = sample.buffer() {
                            let pts_ms = buffer.pts().map_or(0, |t| t.mseconds());
                            let keyframe = is_video_keyframe(buffer);
                            if keyframe && let Ok(mut pacer) = produced.lock() {
                                pacer.keyframe_produced(Instant::now());
                            }
                            if let Ok(map) = buffer.map_readable() {
                                pub_v.push_video(pts_ms, keyframe, map.as_slice().to_vec());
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
    let (scaler, encoder_input) = if !d3d_capture {
        ("videoconvertscale", "")
    } else if matches!(codec, Codec::H264Gpu) {
        ("d3d11convert", "d3d11download ! ")
    } else {
        (
            "d3d11convert",
            "d3d11download ! videoconvert ! video/x-raw,format=I420 ! ",
        )
    };
    format!(
        "{scaler} ! capsfilter name=main_size caps={} ! {encoder_input}{encoder}",
        main_caps(preset, d3d_capture),
    )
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
        Codec::H264Gpu => hardware_encoders(preset)
            .into_iter()
            .next()
            .context("Codificador H.264 por hardware indisponível."),
        Codec::H265Gpu | Codec::Av1Gpu => {
            bail!("Codificador {} ainda não suportado.", codec.label())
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
    let available = Encoders {
        gpu: hardware,
        openh264: gst::ElementFactory::find("openh264enc").is_some(),
        ..Encoders::default()
    };
    // Measure the codec Broadcast::start will stream: the first that works.
    let mut failure = None;
    for codec in codec::candidates(encoder, available) {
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
    if matches!(codec, Codec::H264Gpu) {
        return hardware_encoders(preset)
            .into_iter()
            .find_map(|encoder| benchmark_encoder(codec, &encoder).ok())
            .context("Nenhum codificador de hardware completou o teste.");
    }
    benchmark_encoder(codec, &encoder_pipeline(codec, preset, threads)?)
}

fn benchmark_encoder(codec: Codec, encoder: &str) -> Result<u32> {
    let format = if matches!(codec, Codec::H264Gpu) {
        "NV12"
    } else {
        "I420"
    };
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
            let format = if matches!(codec, Codec::H264Gpu) {
                "NV12"
            } else {
                "I420"
            };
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
            let format = if matches!(codec, Codec::H264Gpu) {
                "NV12"
            } else {
                "I420"
            };
            format!(
                "{source} name=capture_video ! {raw_caps} ! {queue} ! \
                videoconvertscale add-borders=true ! video/x-raw,format={format},width={width},height={height},pixel-aspect-ratio=1/1"
            )
        }
    })
}

#[cfg(target_os = "linux")]
fn va_encoder(preset: Preset) -> Option<String> {
    let (factory, encoder) = ["vah264enc", "vah264lpenc"].into_iter().find_map(|name| {
        Some((
            name,
            gst::ElementFactory::find(name)?.create().build().ok()?,
        ))
    })?;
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
    Some(format!(
        "{factory} name=video_encoder {settings} ! h264parse config-interval=-1 ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au"
    ))
}

#[cfg(target_os = "linux")]
fn hardware_encoders(preset: Preset) -> Vec<String> {
    va_encoder(preset).into_iter().collect()
}

#[cfg(test)]
mod tests {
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
        let preset = PRESETS[0];
        let Some(encoder) = hardware_encoders(preset)
            .into_iter()
            .find(|encoder| encoder_takes_d3d11_memory(encoder))
        else {
            eprintln!("skipping: no hardware H.264 encoder takes D3D11 memory");
            return Ok(());
        };
        if gst::ElementFactory::find("d3d11testsrc").is_none() {
            eprintln!("skipping: d3d11testsrc unavailable");
            return Ok(());
        }
        let pipeline = gst::parse::launch(&format!(
            "d3d11testsrc num-buffers=30 ! \
             video/x-raw(memory:D3D11Memory),format=BGRA,width=1920,height=1080,framerate=30/1 ! \
             {} ! fakesink",
            encode_branch(Codec::H264Gpu, preset, true, &encoder),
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
        let input = input.context("encoder input caps")?;
        assert!(
            input
                .features(0)
                .is_some_and(|features| features.contains("memory:D3D11Memory")),
            "encoder input left the GPU: {input}"
        );
        Ok(())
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
            moq::SubscriberCallbacks {
                on_video: Arc::new(move |_pts, kf, _payload| {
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
                            pub_v.push_video(pts, kf, map.as_slice().to_vec());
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

#[cfg(windows)]
fn hardware_encoders(preset: Preset) -> Vec<String> {
    ["amfh264enc", "mfh264enc"].into_iter().filter_map(|factory| {
        let encoder = gst::ElementFactory::make(factory).build().ok()?;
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
        Some(format!(
            "{factory} name=video_encoder {settings} ! h264parse config-interval=-1 ! video/x-h264,stream-format=byte-stream,alignment=au"
        ))
    }).collect()
}
