use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::prelude::*;
use gst_webrtc::{
    WebRTCICEConnectionState, WebRTCICEGatheringState, WebRTCPeerConnectionState,
    WebRTCRTPTransceiver, WebRTCRTPTransceiverDirection, WebRTCSDPType, WebRTCSessionDescription,
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    audio,
    capture::{self, Capture, CaptureSource},
    diagnostics::Diagnostics,
    display::Target,
    metrics::{self, Metrics, Sample},
    preferences::{OpusMode, OpusSettings, VideoEncoder},
    preview::Preview,
    quality::{Adaptive, Performance, Quality, ViewQuality, smaller_profile},
    signal::{Kind, Signal},
};

pub const STUN: &str = "stun://stun.l.google.com:19302";

pub fn configure_ice(rtc: &gst::Element, lan: bool, log: &Diagnostics) {
    if lan {
        return;
    }
    rtc.set_property("stun-server", STUN);
    if let Ok(server) = std::env::var("JANJINHA_TURN_SERVER") {
        let server = server.trim();
        if (server.starts_with("turn://") || server.starts_with("turns://"))
            && rtc.emit_by_name::<bool>("add-turn-server", &[&server])
        {
            log.info("ice", "Rota alternativa TURN habilitada para a mídia.");
        } else {
            log.warn(
                "ice",
                "JANJINHA_TURN_SERVER inválido. Confira a configuração TURN.",
            );
        }
    }
}
pub const MAX_PEERS: usize = 8;
const INVITE_LIFETIME: Duration = Duration::from_secs(600);
const ENCODER_TIMEOUT: Duration = Duration::from_secs(4);
const ICE_TIMEOUT: Duration = Duration::from_secs(9);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "720p30",
        width: 1280,
        height: 720,
        fps: 30,
        kbps: 3000,
    },
    Preset {
        id: "1080p30",
        width: 1920,
        height: 1080,
        fps: 30,
        kbps: 5000,
    },
    Preset {
        id: "1080p60",
        width: 1920,
        height: 1080,
        fps: 60,
        kbps: 8000,
    },
];

#[derive(Clone, Copy)]
enum Codec {
    Vp8,
    H264Gpu,
    OpenH264,
}

impl Codec {
    fn set_bitrate(self, encoder: &gst::Element, kbps: u32) {
        match self {
            Self::Vp8 => encoder.set_property("target-bitrate", (kbps * 1000) as i32),
            Self::H264Gpu => encoder.set_property_from_str("bitrate", &kbps.to_string()),
            Self::OpenH264 => encoder.set_property_from_str("bitrate", &(kbps * 1000).to_string()),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8 · CPU",
            Self::H264Gpu => "H.264 · GPU",
            Self::OpenH264 => "OpenH264 · CPU",
        }
    }

    fn rtp_pipeline(self) -> &'static str {
        match self {
            Self::Vp8 => {
                "rtpvp8pay pt=96 mtu=1200 picture-id-mode=15-bit !                 application/x-rtp,media=video,encoding-name=VP8,clock-rate=90000,payload=96"
            }
            Self::H264Gpu | Self::OpenH264 => {
                "rtph264pay pt=96 mtu=1200 config-interval=-1 aggregate-mode=zero-latency !                 application/x-rtp,media=video,encoding-name=H264,clock-rate=90000,payload=96,packetization-mode=(string)1,level-asymmetry-allowed=(string)1"
            }
        }
    }
}

pub struct Broadcast {
    id: Uuid,
    title: String,
    pipeline: gst::Pipeline,
    video: gst::Element,
    audio: Option<gst::Element>,
    raw_video: gst::Element,
    video_layers: Vec<VideoLayer>,
    rate_limit: Option<RateLimit>,
    setup: BroadcastOptions,
    captured_audio: Option<audio::Source>,
    codec: Codec,
    preset: Preset,
    requested: Preset,
    nominal: Preset,
    display: usize,
    lan: bool,
    peers: Vec<Peer>,
    log: Diagnostics,
    metrics: Metrics,
    target: Target,
    audio_source: &'static str,
    nick: String,
    adaptive: Option<Adaptive>,
    app_audio: Option<audio::AppCapture>,
    _capture: Option<Capture>,
    started: Instant,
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
    pub quality: ViewQuality,
}

struct Peer {
    pipeline: gst::Pipeline,
    bin: gst::Bin,
    rtc: gst::Element,
    tee_pads: Vec<(gst::Element, gst::Pad)>,
    id: Uuid,
    created: Instant,
    offer: Option<String>,
    answer: Option<String>,
    failed: bool,
    answered_at: Option<Instant>,
    last_state: &'static str,
    last_ice_state: Option<WebRTCICEConnectionState>,
    quality: ViewQuality,
    video_layer: Option<Preset>,
    last_stats: Instant,
    slow_connection_reported: bool,
    ended_at: Option<Instant>,
    network: metrics::SharedNetwork,
    video_overruns: Arc<AtomicU64>,
    audio_overruns: Arc<AtomicU64>,
    congested: bool,
    video_source: gst::Element,
    nick: Option<String>,
}

struct VideoLayer {
    pipeline: gst::Pipeline,
    source: gst::Element,
    bin: gst::Bin,
    tee: gst::Element,
    pad: Option<gst::Pad>,
    preset: Preset,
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
        let mut limiter = control.lock().unwrap();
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
    record("Aceleração", &["mfh264enc", "d3d11convert"]);
    record("Rede", &["webrtcbin", "nicesrc"]);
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
    let mut needed = vec![
        "webrtcbin",
        "nicesrc",
        "opusenc",
        "rtpopuspay",
        "vp8enc",
        "rtpvp8pay",
    ];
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
        let gpu = !test
            && options.encoder == VideoEncoder::Automatic
            && options.hardware
            && h264_encoder(PRESETS[1]).is_some();
        let codec = if options.encoder == VideoEncoder::OpenH264 {
            Codec::OpenH264
        } else {
            Codec::Vp8
        };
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
        let audio_pipeline = audio
            .as_ref()
            .map(|source| {
                if test {
                    Ok("audiotestsrc name=capture_audio is-live=true freq=440 volume=0.15".into())
                } else {
                    source
                        .pipeline()
                        .context("Falha ao configurar a fonte de áudio")
                }
            })
            .transpose()?;
        let audio_label = audio.as_ref().map_or("sem áudio", |source| {
            if test { "tom de teste" } else { source.label() }
        });
        let open = |capture: &Capture, codec, preset| {
            let video = video_source(capture, preset, codec)?;
            let encoder = encoder_pipeline(codec, preset, threads)?;
            Self::open(
                &video,
                &encoder,
                audio_pipeline.as_deref(),
                audio.as_ref(),
                audio_label,
                codec,
                preset,
                capture,
                &options,
                log.clone(),
            )
        };
        let mut accelerated = None;
        if gpu {
            match open(&capture, Codec::H264Gpu, preset(&capture, Codec::H264Gpu)) {
                Ok(broadcast) => accelerated = Some(broadcast),
                Err(error) => {
                    log.warn(
                        "vídeo",
                        format_args!(
                            "Falha ao iniciar H.264 na GPU · {error:#} · tentando VP8 na CPU"
                        ),
                    );
                    #[cfg(target_os = "linux")]
                    capture.refresh_remote()?;
                }
            }
        }
        let mut broadcast = match accelerated {
            Some(broadcast) => broadcast,
            None => open(&capture, codec, preset(&capture, codec))?,
        };
        let preset = broadcast.preset;
        broadcast.requested = requested(broadcast.codec);
        broadcast.adaptive = Adaptive::new(options.quality, preset.kbps);
        if let Some(adaptive) = &broadcast.adaptive {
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
                "Captura iniciada · fonte={} · {}×{} a {} fps · {} · áudio={audio_label}{}",
                capture.display.target.name(),
                preset.width,
                preset.height,
                preset.fps,
                broadcast.codec.label(),
                audio.as_ref().map_or_else(String::new, |_| format!(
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
        let download = if cfg!(windows) && matches!(codec, Codec::H264Gpu) {
            "d3d11download ! "
        } else {
            ""
        };
        let audio_branch = audio_pipeline.map_or_else(String::new, |source| {
            let opus = options.opus;
            let channels = if opus.stereo { 2 } else { 1 };
            let mode = if opus.mode == OpusMode::Voice { "voice" } else { "generic" };
            let fec = opus.fec;
            let dtx = opus.dtx;
            let loss = if fec { 5 } else { 0 };
            format!(
                "{source} ! audioconvert ! audioresample ! \
                 capsfilter name=audio_pcm caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels={channels} ! \
                 opusenc audio-type={mode} frame-size=10 bitrate={} inband-fec={fec} dtx={dtx} packet-loss-percentage={loss} ! \
                 tee name=audio allow-not-linked=true ! \
                 queue max-size-buffers=4 leaky=downstream ! fakesink sync=false async=false",
                opus.kbps * 1000,
            )
        });
        let automatic = matches!(options.quality, Quality::Auto { .. });
        let main_profile = if automatic {
            let scaler = if download.is_empty() {
                "videoconvertscale"
            } else {
                "d3d11convert"
            };
            format!(
                "{scaler} ! capsfilter name=main_size caps={} ! ",
                main_caps(preset, codec),
            )
        } else {
            String::new()
        };
        let description = format!(
            "{video} ! tee name=raw_video ! \
             queue name=encoder_queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             {main_profile}{encoder} ! tee name=video allow-not-linked=true ! \
             queue max-size-buffers=2 leaky=downstream ! fakesink sync=false async=false \
             raw_video. ! queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             valve name=preview_gate drop=true drop-mode=forward-sticky-events ! \
             {download}videoconvertscale ! video/x-raw,format=RGBA,width=(int)[1,960],pixel-aspect-ratio=1/1 ! \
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
                if !rate.lock().unwrap().accepts(Instant::now()) {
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
        let rate_limit = if automatic {
            let pad = pipeline
                .by_name("encoder_queue")
                .and_then(|queue| queue.static_pad("src"))
                .context("Fila do codificador indisponível.")?;
            Some(limit_frame_rate(&pad, None)?)
        } else {
            None
        };
        let video = pipeline.by_name("video").context("Vídeo indisponível.")?;
        let metrics = Metrics::attach(&pipeline, &video)?;
        let preview = Preview::attach(&pipeline, options.preview)?;
        let mut broadcast = Self {
            id: options.id,
            title: options.title.clone(),
            video,
            audio: pipeline.by_name("audio"),
            raw_video: pipeline
                .by_name("raw_video")
                .context("Vídeo bruto indisponível.")?,
            video_layers: Vec::new(),
            rate_limit,
            setup: options.clone(),
            captured_audio: audio.cloned(),
            pipeline,
            codec,
            preset,
            requested: preset,
            nominal: preset,
            display: capture.display.id,
            lan: options.lan,
            peers: Vec::new(),
            log,
            metrics,
            target: capture.display.target,
            audio_source,
            nick: options.nick.clone(),
            adaptive: None,
            app_audio: None,
            _capture: None,
            started: Instant::now(),
            preview,
        };
        broadcast
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| {
                anyhow!(broadcast.media_error().unwrap_or_else(|| error.to_string()))
            })?;
        #[cfg(target_os = "linux")]
        if let Some(audio) = audio.filter(|_| !matches!(capture.display.target, Target::Test)) {
            broadcast.app_audio =
                audio::AppCapture::start(audio, &broadcast.pipeline, broadcast.log.clone())?;
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut ready = (false, false);
        while Instant::now() < deadline {
            if let Some(error) = broadcast.media_error() {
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
        bail!(
            "A fonte de áudio ({audio_source}) não entregou amostras. Confira se a fonte selecionada está disponível."
        );
    }

    pub fn media_error(&mut self) -> Option<String> {
        for message in self.pipeline.bus()?.iter() {
            use gst::MessageView;
            match message.view() {
                MessageView::Error(error) => {
                    let gst_error = error.error();
                    let label = match error.src().map(|src| src.name()).as_deref() {
                        Some("capture_video") => self.target.name(),
                        Some("capture_audio") => self.audio_source,
                        _ => "pipeline",
                    };
                    let domain = gst_error.domain();
                    if let Some(peer) = self.peers.iter_mut().find(|peer| {
                        error.src().is_some_and(|src| {
                            src == peer.bin.upcast_ref::<gst::Object>()
                                || src.has_as_ancestor(&peer.bin)
                        })
                    }) {
                        peer.failed = true;
                        self.log.warn(
                            "webrtc",
                            format_args!("amigo={} erro do GStreamer ({domain:?})", peer.label()),
                        );
                        continue;
                    }
                    if let Some(layer) = self.video_layers.iter().find(|layer| {
                        error.src().is_some_and(|src| {
                            src == layer.bin.upcast_ref::<gst::Object>()
                                || src.has_as_ancestor(&layer.bin)
                        })
                    }) {
                        let preset = layer.preset;
                        self.log.warn(
                            "vídeo",
                            format_args!(
                                "Falha no perfil {}×{} a {} fps · {gst_error}",
                                preset.width, preset.height, preset.fps,
                            ),
                        );
                        self.peers.retain(|peer| peer.video_layer != Some(preset));
                        self.release_unused_layers();
                        continue;
                    }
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
                    return Some(format!("Falha na captura ({label}) · {gst_error}"));
                }
                MessageView::Warning(warning) => {
                    self.log.warn(
                        "gstreamer",
                        format_args!("Aviso do pipeline ({:?})", warning.error().domain()),
                    );
                }
                MessageView::Eos(..) => {
                    return Some("A captura de tela ou áudio foi encerrada.".into());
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
        self.peers
            .iter()
            .filter(|peer| matches!(peer.last_state, "connected" | "connecting"))
            .count()
    }

    pub fn monitor(&mut self, total_viewers: usize) {
        self.metrics.poll(self.preset.fps, &self.log);
        self.expire_invites();
        for peer in &mut self.peers {
            peer.monitor(&self.log);
        }
        if let Some(adaptive) = &mut self.adaptive {
            let mut viewers = 0;
            let mut congested = true;
            let mut losses = Vec::new();
            for peer in self.peers.iter().filter(|peer| {
                peer.video_layer.is_none() && matches!(peer.last_state, "connected" | "connecting")
            }) {
                viewers += 1;
                congested &= peer.congested;
                let network = *peer.network.lock().unwrap();
                if let Some(part) = network.video.fraction_lost.filter(|_| {
                    network
                        .sampled_at
                        .is_some_and(|time| time.elapsed() < Duration::from_secs(9))
                }) {
                    losses.push(part);
                }
            }
            // The original profile is one shared encoded stream. A bad route
            // from one friend must not lower quality for every healthy friend;
            // that viewer can select a dedicated smaller layer. Adapt the
            // shared stream only when every connected original viewer reports
            // pressure, using the best of those routes as the threshold.
            let loss = (viewers > 0 && losses.len() == viewers)
                .then(|| losses.into_iter().reduce(f64::min))
                .flatten();
            congested &= viewers > 0;
            let slow = self.metrics.latest.is_some_and(|sample| {
                sample.capture_fps * 10 >= self.preset.fps * 9
                    && sample.encoded_fps * 5 < self.preset.fps * 4
            });
            if let Some(change) =
                adaptive.adjust(viewers, total_viewers.max(viewers), loss, congested, slow)
            {
                if let Some(encoder) = self.pipeline.by_name("video_encoder") {
                    self.codec.set_bitrate(&encoder, change.kbps);
                }
                let profile = smaller_profile(self.nominal, change.step);
                if let Some(size) = self.pipeline.by_name("main_size")
                    && (self.preset.width, self.preset.height, self.preset.fps)
                        != (profile.width, profile.height, profile.fps)
                {
                    if (self.preset.width, self.preset.height) != (profile.width, profile.height) {
                        size.set_property_from_str("caps", &main_caps(profile, self.codec));
                    }
                    if self.preset.fps != profile.fps
                        && let Some(limit) = &self.rate_limit
                    {
                        *limit.lock().unwrap() =
                            (profile.fps < self.nominal.fps).then(|| FrameRate::new(profile.fps));
                    }
                    self.preset = profile;
                }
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
        BroadcastStatus {
            id: self.id,
            title: self.title.clone(),
            revision: self.setup.revision,
            codec: self.codec.label(),
            display: self.display,
            preset: self.preset,
            peers: self.peers.iter().map(Peer::status).collect(),
            source: self.target.name(),
            audio_source: self.audio_source,
            audio_enabled: self.audio.is_some(),
            metrics: self.metrics.latest,
            nick: self.nick.clone(),
            target_kbps: self
                .adaptive
                .as_ref()
                .map_or(self.preset.kbps, |auto| auto.target_kbps),
            automatic: self.adaptive.is_some(),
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
        for layer in &self.video_layers {
            if let Some(encoder) = layer.bin.by_name("video_encoder") {
                Codec::Vp8.set_bitrate(&encoder, layer.preset.kbps.min(requested.kbps));
            }
        }
        self.requested = requested;
        self.preset.kbps = requested.kbps;
        self.nominal.kbps = requested.kbps;
        self.setup.quality = quality;
        self.adaptive = Adaptive::new(quality, requested.kbps);
        self.log.info(
            "desempenho",
            format_args!(
                "Bitrate alterado ao vivo · alvo={} kb/s · automático={}",
                requested.kbps,
                self.adaptive.is_some()
            ),
        );
        Ok(true)
    }

    pub fn invite(&mut self, quality: ViewQuality) -> Result<(Uuid, String)> {
        self.expire_invites();
        ensure!(
            self.peers.len() < MAX_PEERS,
            "A transmissão aceita até {MAX_PEERS} conexões."
        );
        let profile = view_preset(self.nominal, quality);
        let result = (|| {
            let (video, codec) = if let Some(profile) = profile {
                let index = if let Some(index) = self
                    .video_layers
                    .iter()
                    .position(|item| item.preset == profile)
                {
                    index
                } else {
                    self.video_layers.push(VideoLayer::open(self, profile)?);
                    self.video_layers.len() - 1
                };
                (&self.video_layers[index].tee, Codec::Vp8)
            } else {
                (&self.video, self.codec)
            };
            let mut peer = Peer::add(self, video, codec, quality, profile)?;
            let code = peer.create_offer(self.lan, &self.nick, &self.title, &self.log)?;
            peer.offer = Some(code.clone());
            let id = peer.id;
            if let Some(profile) = profile {
                self.log.info(
                    "vídeo",
                    format_args!(
                        "Espectador={} · {}×{} a {} fps · alvo={} kb/s",
                        peer.label(),
                        profile.width,
                        profile.height,
                        profile.fps,
                        profile.kbps,
                    ),
                );
            }
            self.peers.push(peer);
            Ok((id, code))
        })();
        self.release_unused_layers();
        result
    }

    fn release_unused_layers(&mut self) {
        self.video_layers.retain(|layer| {
            self.peers
                .iter()
                .any(|peer| peer.video_layer == Some(layer.preset))
        });
    }

    pub fn answer(&mut self, answer: Signal) -> Result<()> {
        self.expire_invites();
        let peer = self
            .peers
            .iter_mut()
            .find(|peer| peer.id == answer.id)
            .context("A resposta é de outro convite ou o convite expirou.")?;
        peer.apply_answer(answer.sdp, answer.nick, self.lan, &self.log)
    }

    pub fn remove(&mut self, id: Uuid) {
        self.peers.retain(|peer| {
            if peer.id != id {
                return true;
            }
            self.log
                .info("webrtc", format_args!("amigo={} removido", peer.label()));
            false
        });
        self.release_unused_layers();
    }

    fn expire_invites(&mut self) {
        self.peers.retain(|peer| {
            let active = if peer.answer.is_some() {
                peer.ended_at
                    .is_none_or(|ended| ended.elapsed() < Duration::from_secs(30))
            } else {
                peer.created.elapsed() < INVITE_LIFETIME
            };
            if !active {
                let reason = if peer.answer.is_some() {
                    "conexão encerrada"
                } else {
                    "convite expirado"
                };
                self.log
                    .info("webrtc", format_args!("amigo={} {reason}", peer.label()));
            }
            active
        });
        self.release_unused_layers();
    }
}

impl Drop for Broadcast {
    fn drop(&mut self) {
        drop(self.app_audio.take());
        let _ = self.pipeline.set_state(gst::State::Null);
        let _ = self.pipeline.state(Some(gst::ClockTime::from_seconds(2)));
        self.peers.clear();
        self.video_layers.clear();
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

impl VideoLayer {
    fn open(broadcast: &Broadcast, preset: Preset) -> Result<Self> {
        let download = if cfg!(windows) && matches!(broadcast.codec, Codec::H264Gpu) {
            "d3d11download ! "
        } else {
            ""
        };
        let encoder = vp8_encoder(preset, 2);
        let Preset {
            width, height, fps, ..
        } = preset;
        let bin = gst::parse::bin_from_description(
            &format!(
                "queue name=layer_queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
                 {download}videoconvertscale ! video/x-raw,format=I420,width={width},height={height},pixel-aspect-ratio=1/1 ! \
                 {encoder}"
            ),
            true,
        )?;
        let input = bin
            .static_pad("sink")
            .context("Entrada do perfil indisponível.")?;
        let output = bin
            .by_name("layer_queue")
            .and_then(|queue| queue.static_pad("src"))
            .context("Saída do perfil indisponível.")?;
        limit_frame_rate(&output, Some(fps))?;
        let tee = gst::ElementFactory::make("tee")
            .property("allow-not-linked", true)
            .build()?;
        broadcast.pipeline.add(&bin)?;
        let mut layer = Self {
            pipeline: broadcast.pipeline.clone(),
            source: broadcast.raw_video.clone(),
            bin,
            tee,
            pad: None,
            preset,
        };
        layer.pipeline.add(&layer.tee)?;
        layer.bin.link(&layer.tee)?;
        layer.tee.sync_state_with_parent()?;
        layer.bin.sync_state_with_parent()?;
        let pad = layer
            .source
            .request_pad_simple("src_%u")
            .context("Vídeo bruto indisponível.")?;
        layer.pad = Some(pad.clone());
        pad.link(&input)?;
        Ok(layer)
    }
}

impl Drop for VideoLayer {
    fn drop(&mut self) {
        if let Some(pad) = self.pad.take() {
            if let Some(input) = pad.peer() {
                let _ = pad.unlink(&input);
            }
            self.source.release_request_pad(&pad);
        }
        let _ = self.bin.set_state(gst::State::Null);
        let _ = self.pipeline.remove(&self.bin);
        if self.tee.parent().is_some() {
            let _ = self.tee.set_state(gst::State::Null);
            let _ = self.pipeline.remove(&self.tee);
        }
    }
}

impl Peer {
    fn add(
        broadcast: &Broadcast,
        video: &gst::Element,
        codec: Codec,
        quality: ViewQuality,
        video_layer: Option<Preset>,
    ) -> Result<Self> {
        let audio = broadcast.audio.as_ref().map(|_| {
            "queue name=audio_in max-size-time=120000000 max-size-bytes=0 max-size-buffers=12 leaky=downstream ! \
             rtpopuspay pt=111 mtu=1200 ! application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,payload=111 ! rtc."
        }).unwrap_or_default();
        let description = format!(
            "webrtcbin name=rtc bundle-policy=max-bundle latency=80 \
             queue name=video_in max-size-time=180000000 max-size-bytes=0 max-size-buffers=8 leaky=downstream ! {} ! rtc. \
             {audio}",
            codec.rtp_pipeline(),
        );
        let bin = gst::parse::bin_from_description(&description, false)?;
        let rtc = bin.by_name("rtc").context("WebRTC indisponível.")?;
        configure_ice(&rtc, broadcast.lan, &broadcast.log);
        let mut peer = Self {
            pipeline: broadcast.pipeline.clone(),
            bin,
            rtc,
            tee_pads: Vec::new(),
            id: Uuid::new_v4(),
            created: Instant::now(),
            offer: None,
            answer: None,
            failed: false,
            answered_at: None,
            last_state: "pending",
            last_ice_state: None,
            quality,
            video_layer,
            last_stats: Instant::now(),
            slow_connection_reported: false,
            ended_at: None,
            network: Default::default(),
            video_overruns: Arc::default(),
            audio_overruns: Arc::default(),
            congested: false,
            video_source: video.clone(),
            nick: None,
        };
        for pad in peer.rtc.sink_pads() {
            let transceiver = pad.property::<WebRTCRTPTransceiver>("transceiver");
            transceiver.set_direction(WebRTCRTPTransceiverDirection::Sendonly);
        }
        broadcast.pipeline.add(&peer.bin)?;
        let tracks = [
            Some(("video_in", video, &peer.video_overruns)),
            broadcast
                .audio
                .as_ref()
                .map(|audio| ("audio_in", audio, &peer.audio_overruns)),
        ];
        for (name, _, overruns) in tracks.into_iter().flatten() {
            let queue = peer
                .bin
                .by_name(name)
                .context("Fila WebRTC indisponível.")?;
            let overruns = overruns.clone();
            queue.connect("overrun", false, move |_| {
                overruns.fetch_add(1, Ordering::Relaxed);
                None
            });
            let target = queue
                .static_pad("sink")
                .context("Entrada da fila indisponível.")?;
            let input = gst::GhostPad::builder_with_target(&target)?
                .name(name)
                .build();
            input.set_active(true)?;
            peer.bin.add_pad(&input)?;
        }
        peer.bin.sync_state_with_parent()?;
        for (name, tee, _) in tracks.into_iter().flatten() {
            let input = peer
                .bin
                .static_pad(name)
                .context("Entrada da conexão indisponível.")?;
            let output = tee
                .request_pad_simple("src_%u")
                .context("Saída de mídia indisponível.")?;
            peer.tee_pads.push((tee.clone(), output.clone()));
            output.link(&input)?;
        }
        Ok(peer)
    }

    fn create_offer(
        &self,
        lan: bool,
        nick: &str,
        title: &str,
        log: &Diagnostics,
    ) -> Result<String> {
        // The payloaders supply the negotiated RTP caps, including H.264 parameters.
        let deadline = Instant::now() + ENCODER_TIMEOUT;
        while self
            .rtc
            .sink_pads()
            .iter()
            .any(|pad| pad.current_caps().is_none())
        {
            ensure!(
                Instant::now() < deadline,
                "O codificador ainda não produziu mídia para o convite. Mova o cursor na tela compartilhada e tente novamente."
            );
            thread::sleep(Duration::from_millis(20));
        }
        for pad in self.rtc.sink_pads() {
            if pad
                .current_caps()
                .and_then(|caps| caps.structure(0)?.get::<String>("media").ok())
                .as_deref()
                == Some("video")
            {
                pad.property::<WebRTCRTPTransceiver>("transceiver")
                    .set_property("do-nack", true);
            }
        }
        let reply = rtc_request(&self.rtc, "create-offer", &None::<gst::Structure>)?
            .context("O WebRTC não respondeu ao gerar o convite.")?;
        let offer = reply.get::<WebRTCSessionDescription>("offer")?;
        rtc_request(&self.rtc, "set-local-description", &offer)?;

        let sdp = local_sdp(&self.rtc, lan)?;
        metrics::report_candidates("convite", &self.label(), &sdp, lan, log);
        Signal {
            id: self.id,
            kind: Kind::Offer,
            sdp,
            lan,
            nick: Some(nick.to_owned()),
            title: Some(title.to_owned()),
        }
        .encode()
    }

    fn apply_answer(
        &mut self,
        sdp: String,
        nick: Option<String>,
        lan: bool,
        log: &Diagnostics,
    ) -> Result<()> {
        if let Some(existing) = &self.answer {
            ensure!(
                existing == &sdp,
                "Esse convite já foi usado. Gere outro para o próximo amigo."
            );
            return Ok(());
        }
        let description = gst_sdp::SDPMessage::parse_buffer(sdp.as_bytes())
            .context("A resposta contém dados de conexão inválidos.")?;
        let description = WebRTCSessionDescription::new(WebRTCSDPType::Answer, description);
        rtc_request(&self.rtc, "set-remote-description", &description)?;
        metrics::report_candidates("resposta", &self.label(), &sdp, lan, log);
        self.answered_at = Some(Instant::now());
        self.answer = Some(sdp);
        self.nick = nick;
        self.offer = None;
        Ok(())
    }

    fn label(&self) -> String {
        self.id.simple().to_string()[..8].to_owned()
    }

    fn monitor(&mut self, log: &Diagnostics) {
        let state = self.connection_state();
        if matches!(state, "failed" | "disconnected") {
            self.ended_at.get_or_insert_with(Instant::now);
        } else {
            self.ended_at = None;
        }
        let ice = self
            .rtc
            .property::<WebRTCICEConnectionState>("ice-connection-state");
        if state != self.last_state || self.last_ice_state != Some(ice) {
            log.info(
                "webrtc",
                format_args!("amigo={} estado={state} · ICE={ice:?}", self.label()),
            );
            if state == "failed" {
                log.warn("webrtc", format_args!(
                    "amigo={} nenhum caminho de mídia ICE funcionou. Confira UDP no firewall ou configure TURN.",
                    self.label()
                ));
            }
            if state == "connected" && self.last_state != state {
                self.request_keyframe();
            }
            self.last_state = state;
            self.last_ice_state = Some(ice);
        }
        if state == "connecting"
            && self
                .answered_at
                .is_some_and(|time| time.elapsed() > Duration::from_secs(20))
            && !self.slow_connection_reported
        {
            log.warn(
                "webrtc",
                format_args!("amigo={} aguardando conexão há mais de 20 s", self.label()),
            );
            self.slow_connection_reported = true;
        }
        if state == "connected" && self.last_stats.elapsed() >= Duration::from_secs(3) {
            let video = self.video_overruns.swap(0, Ordering::Relaxed);
            self.congested = video >= 8 && self.network.lock().unwrap().sampled_at.is_some();
            let audio = self.audio_overruns.swap(0, Ordering::Relaxed);
            if video > 0 {
                self.request_keyframe();
            }
            if video > 0 || audio > 0 {
                log.warn(
                    "webrtc",
                    format_args!(
                        "amigo={} · fila de envio cheia · descartes vídeo={video} · áudio={audio}",
                        self.label(),
                    ),
                );
            }
            metrics::poll_network(
                &self.rtc,
                self.label(),
                log.clone(),
                self.network.clone(),
                false,
            );
            self.last_stats = Instant::now();
        }
    }

    fn request_keyframe(&self) {
        if let Some(pad) = self.video_source.static_pad("sink") {
            pad.push_event(
                gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build(),
            );
        }
    }

    fn connection_state(&self) -> &'static str {
        use WebRTCPeerConnectionState::*;
        match self
            .rtc
            .property::<WebRTCPeerConnectionState>("connection-state")
        {
            _ if self.failed => "failed",
            _ if self.answer.is_none() => "pending",
            Connected => "connected",
            Disconnected => "disconnected",
            Failed | Closed => "failed",
            _ => "connecting",
        }
    }

    fn status(&self) -> PeerStatus {
        let state = self.connection_state();
        PeerStatus {
            id: self.id,
            state,
            invite: self.offer.clone(),
            network: *self.network.lock().unwrap(),
            nick: self.nick.clone(),
            quality: self.quality,
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        for (tee, pad) in self.tee_pads.drain(..) {
            if let Some(input) = pad.peer() {
                let _ = pad.unlink(&input);
            }
            tee.release_request_pad(&pad);
        }
        let _ = self.bin.set_state(gst::State::Null);
        if self.bin.parent().is_some() {
            let _ = self.pipeline.remove(&self.bin);
        }
    }
}

pub fn local_sdp(rtc: &gst::Element, lan: bool) -> Result<String> {
    let deadline = Instant::now()
        + if lan {
            Duration::from_secs(3)
        } else {
            ICE_TIMEOUT
        };
    while rtc.property::<WebRTCICEGatheringState>("ice-gathering-state")
        != WebRTCICEGatheringState::Complete
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(30));
    }
    let description = rtc
        .property::<Option<WebRTCSessionDescription>>("local-description")
        .context("O WebRTC não gerou uma descrição da conexão.")?;
    let sdp = description.sdp().as_text()?;
    ensure!(
        sdp.lines().any(|line| line.starts_with("a=candidate:")),
        "Nenhum endereço de rede disponível para a conexão."
    );
    Ok(sdp)
}

pub fn rtc_request(
    rtc: &gst::Element,
    action: &str,
    arg: &dyn gst::glib::value::ToValue,
) -> Result<Option<gst::Structure>> {
    let (send, receive) = mpsc::channel();
    let promise = gst::Promise::with_change_func(move |result| {
        let _ = send.send(result.map(|reply| reply.map(gst::StructureRef::to_owned)));
    });
    rtc.emit_by_name::<()>(action, &[arg, &promise]);
    let reply = receive
        .recv_timeout(Duration::from_secs(5))
        .context("O WebRTC demorou para responder.")?
        .map_err(|error| anyhow!("A operação WebRTC falhou: {error:?}"))?;
    if let Some(error) = reply
        .as_ref()
        .and_then(|s| s.get::<gst::glib::Error>("error").ok())
    {
        bail!("Falha na negociação WebRTC: {error}");
    }
    Ok(reply)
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

fn main_caps(preset: Preset, codec: Codec) -> String {
    let memory = if cfg!(windows) && matches!(codec, Codec::H264Gpu) {
        "(memory:D3D11Memory)"
    } else {
        ""
    };
    format!(
        "video/x-raw{memory},width={},height={},pixel-aspect-ratio=1/1",
        preset.width, preset.height
    )
}

fn view_preset(original: Preset, quality: ViewQuality) -> Option<Preset> {
    let mut reduced = Preset {
        id: "reduzida",
        ..original
    };
    let (width, height) = match quality {
        ViewQuality::Original => return None,
        ViewQuality::Economy => {
            reduced.fps = original.fps.min(24);
            reduced.kbps = (original.kbps * 45 / 100).clamp(180, 1200);
            if original.height <= 480 {
                (640, 360)
            } else {
                (854, 480)
            }
        }
        ViewQuality::Custom { resolution, fps } => {
            if let Some(fps) = fps {
                reduced.fps = original.fps.min(fps.value());
            }
            resolution.map_or((original.width, original.height), |limit| {
                limit.dimensions()
            })
        }
    };
    reduced.width = width;
    reduced.height = height;
    let mut reduced = fit(reduced, original.width, original.height);
    if matches!(quality, ViewQuality::Custom { .. }) {
        let pixels_per_second = |profile: Preset| {
            f64::from(profile.width) * f64::from(profile.height) * f64::from(profile.fps)
        };
        let share = pixels_per_second(reduced) / pixels_per_second(original);
        if share >= 1.0 {
            return None;
        }
        reduced.kbps =
            ((f64::from(original.kbps) * share.sqrt()).round() as u32).clamp(180, original.kbps);
    }
    Some(reduced)
}

fn vp8_encoder(preset: Preset, threads: usize) -> String {
    let threads = threads.clamp(1, 6);
    format!(
        "vp8enc name=video_encoder deadline=1 cpu-used={} threads={threads} target-bitrate={} end-usage=cbr lag-in-frames=0 keyframe-max-dist={} error-resilient=default",
        if threads >= 4 { 6 } else { 8 },
        preset.kbps * 1000,
        preset.fps,
    )
}

fn encoder_pipeline(codec: Codec, preset: Preset, threads: usize) -> Result<String> {
    match codec {
        Codec::Vp8 => Ok(vp8_encoder(preset, threads)),
        Codec::H264Gpu => {
            h264_encoder(preset).context("Codificador H.264 por hardware indisponível.")
        }
        Codec::OpenH264 => {
            capture::require("openh264enc")?;
            Ok(format!(
                "openh264enc name=video_encoder usage-type=screen complexity=low rate-control=bitrate bitrate={} gop-size={} multi-thread={} ! \
                 h264parse config-interval=-1 ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au",
                preset.kbps * 1000,
                preset.fps,
                threads.clamp(1, 4),
            ))
        }
    }
}

pub fn test_performance(encoder: VideoEncoder, hardware: bool) -> Result<Performance> {
    let threads = thread::available_parallelism().map_or(2, usize::from);
    let (codec, encoder_fps) = match encoder {
        VideoEncoder::OpenH264 => (Codec::OpenH264, benchmark(Codec::OpenH264, threads)?),
        VideoEncoder::Automatic if hardware && h264_encoder(PRESETS[1]).is_some() => {
            match benchmark(Codec::H264Gpu, threads) {
                Ok(fps) => (Codec::H264Gpu, fps),
                Err(_) => (Codec::Vp8, benchmark(Codec::Vp8, threads)?),
            }
        }
        _ => (Codec::Vp8, benchmark(Codec::Vp8, threads)?),
    };
    Ok(Performance {
        upload_kbps: None,
        threads,
        encoder: codec.label().into(),
        encoder_fps,
    })
}

fn benchmark(codec: Codec, threads: usize) -> Result<u32> {
    let preset = PRESETS[1];
    let encoder = encoder_pipeline(codec, preset, threads)?;
    let (format, upload) = if matches!(codec, Codec::H264Gpu) {
        let upload = if cfg!(windows) {
            "d3d11upload ! video/x-raw(memory:D3D11Memory),format=NV12 ! "
        } else {
            ""
        };
        ("NV12", upload)
    } else {
        ("I420", "")
    };
    let description = format!(
        "videotestsrc num-buffers=90 pattern=ball ! \
        video/x-raw,format={format},width=1920,height=1080,framerate=60/1 ! {upload}{encoder} ! fakesink name=measurement sync=false"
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
            let upload = if cfg!(windows) && matches!(codec, Codec::H264Gpu) {
                " ! d3d11upload ! video/x-raw(memory:D3D11Memory),format=NV12"
            } else {
                ""
            };
            format!(
                "appsrc name=capture_video is-live=true format=time do-timestamp=true max-buffers=1 leaky-type=downstream ! \
                 {queue} ! videorate max-rate={fps} drop-only=true ! videoconvertscale add-borders=true ! \
                 video/x-raw,format={format},width={width},height={height},pixel-aspect-ratio=1/1{upload}"
            )
        }
        #[cfg(windows)]
        Target::Windows { handle, window } => {
            if window && !matches!(codec, Codec::H264Gpu) {
                return Ok(format!(
                    "d3d11screencapturesrc name=capture_video capture-api=wgc window-handle={handle} show-cursor=true ! \
                     video/x-raw(memory:D3D11Memory),format=BGRA ! {queue} ! d3d11download ! \
                     videorate max-rate={fps} drop-only=true ! videoconvertscale add-borders=true ! \
                     video/x-raw,format=I420,width={width},height={height},pixel-aspect-ratio=1/1"
                ));
            }
            let target = if window {
                format!("capture-api=wgc window-handle={handle}")
            } else {
                format!("capture-api=dxgi monitor-handle={handle}")
            };
            let download = if !matches!(codec, Codec::H264Gpu) {
                " ! d3d11download ! videoconvert ! video/x-raw,format=I420"
            } else {
                ""
            };
            format!(
                "d3d11screencapturesrc name=capture_video {target} show-cursor=true ! \
                video/x-raw(memory:D3D11Memory),framerate={fps}/1 ! {queue} ! d3d11convert ! \
                video/x-raw(memory:D3D11Memory),format=NV12,width={width},height={height},pixel-aspect-ratio=1/1{download}"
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
fn h264_encoder(preset: Preset) -> Option<String> {
    let (factory, encoder) = ["vah264enc", "vah264lpenc"].into_iter().find_map(|name| {
        Some((
            name,
            gst::ElementFactory::find(name)?.create().build().ok()?,
        ))
    })?;
    let mut settings = format!("bitrate={}", preset.kbps);
    for (property, value) in [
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

#[cfg(windows)]
fn h264_encoder(preset: Preset) -> Option<String> {
    let factory = gst::ElementFactory::find("mfh264enc")?;
    let caps_features = gst::CapsFeatures::new(["memory:D3D11Memory"]);
    let accepts_gpu = factory.static_pad_templates().iter().any(|pad| {
        pad.direction() == gst::PadDirection::Sink
            && pad
                .caps()
                .iter_with_features()
                .any(|(_, features)| features.is_equal(&caps_features))
    });
    if !accepts_gpu {
        return None;
    }

    let encoder = factory.create().build().ok()?;
    let mut settings = format!("bitrate={}", preset.kbps);
    for (property, value) in [
        ("low-latency", "true".into()),
        ("bframes", "0".into()),
        ("gop-size", preset.fps.to_string()),
        ("rate-control", "cbr".into()),
    ] {
        if encoder.has_property(property) {
            settings.push_str(&format!(" {property}={value}"));
        }
    }
    Some(format!(
        "mfh264enc name=video_encoder {settings} ! h264parse config-interval=-1 ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au"
    ))
}
