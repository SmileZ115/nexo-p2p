use std::{
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use eframe::egui;
use gst::prelude::*;
use gst_video::prelude::*;

use janjinha_core::{codec::VideoFormat, playback::DecodeGate};

use crate::{
    diagnostics::Diagnostics,
    metrics,
    moq::{self, ConnState, MoqAnswer, MoqOffer, SubscriberCallbacks, SubscriberState},
    signal::{Kind, Signal},
};

/// Compressed video allowed to wait in front of the decoder before late
/// deltas are dropped (whole GOPs at a time; keyframes always pass). The queue
/// itself only leaks beyond 2 s, as a backstop.
const MAX_DECODE_BACKLOG: Duration = Duration::from_millis(350);

#[derive(Default)]
struct Playback {
    frame: Mutex<Option<gst::Sample>>,
    last_video_frame: Mutex<Option<Instant>>,
    error: Mutex<Option<String>>,
    frames: AtomicU64,
    rendered: AtomicU64,
    replaced: AtomicU64,
    audio: AtomicU64,
    audio_peak: AtomicU32,
    audio_overruns: AtomicU64,
    video_overruns: AtomicU64,
    compressed_frames: AtomicU64,
    keyframes: AtomicU64,
    video_feedback: Mutex<Option<gst::Pad>>,
    size: AtomicU64,
    visible: AtomicBool,
    audio_output: Mutex<AudioOutput>,
    video_output: Mutex<VideoOutput>,
    viewport: Mutex<egui::ViewportId>,
}

struct VideoOutput {
    width: i32,
    pending_width: Option<(i32, Instant)>,
    elements: Option<(gst::Element, gst::Element)>,
}

impl Default for VideoOutput {
    fn default() -> Self {
        Self {
            width: 1920,
            pending_width: None,
            elements: None,
        }
    }
}

impl VideoOutput {
    fn resize(&self) {
        if let Some((_, filter)) = &self.elements {
            let caps = gst::Caps::builder("video/x-raw")
                .field("format", "RGBA")
                .field("width", gst::IntRange::new(1, self.width))
                .field("height", gst::IntRange::new(1, 2160))
                .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                .build();
            filter.set_property("caps", caps);
        }
    }
}

struct AudioOutput {
    gain: f64,
    muted: bool,
    element: Option<gst::Element>,
}

impl Default for AudioOutput {
    fn default() -> Self {
        Self {
            gain: 1.0,
            muted: false,
            element: None,
        }
    }
}

impl AudioOutput {
    fn apply(&self) {
        if let Some(element) = &self.element {
            element.set_property("mute", self.muted);
            element.set_property("volume", self.gain);
        }
    }
}

pub struct Viewer {
    pipeline: gst::Pipeline,
    subscriber: Arc<SubscriberState>,
    playback: Arc<Playback>,
    id: String,
    last_state: Option<ConnState>,
    last_stats: Instant,
    video_waiting_since: Option<Instant>,
    disconnected_since: Option<Instant>,
    log: Diagnostics,
    pub fps: u64,
    pub render_fps: u64,
    pub has_audio: bool,
    pub audio_buffers: u64,
    pub audio_dbfs: Option<f64>,
    pub skipped_frames: u64,
    pub network: metrics::SharedNetwork,
    playout: Playout,
}

struct Playout {
    latency: u32,
    floor: u32,
    sampled_at: Option<Instant>,
    late: Option<u64>,
}

impl Playout {
    fn new(lan: bool) -> Self {
        let floor = if lan { 35 } else { 85 };
        Self {
            latency: floor,
            floor,
            sampled_at: None,
            late: None,
        }
    }

    fn adjust(&mut self, sample: metrics::Network) -> Option<u32> {
        if sample.sampled_at == self.sampled_at {
            return None;
        }
        self.sampled_at = sample.sampled_at;
        let links = [sample.video, sample.audio];
        let jitter = links
            .iter()
            .filter_map(|link| link.jitter_ms)
            .reduce(f64::max)?;
        let late = links
            .iter()
            .filter_map(|link| link.late)
            .reduce(u64::saturating_add);
        let mut target = (25.0 + 4.0 * jitter)
            .ceil()
            .clamp(f64::from(self.floor), 260.0) as u32;
        // A longer buffer helps late packets. It cannot recover packets that
        // never arrived, so do not grow it based on total loss alone.
        if let Some(late) = late {
            if self
                .late
                .replace(late)
                .is_some_and(|previous| late.saturating_sub(previous) >= 3)
            {
                target = target.max((self.latency + 20).min(260));
            }
        }
        let target = target.max(self.latency.saturating_sub(8));
        if target.abs_diff(self.latency) < 3 {
            return None;
        }
        self.latency = target;
        Some(target)
    }
}

#[cfg(test)]
#[test]
fn playout_buffer_grows_with_jitter_and_recovers_gradually() {
    let mut playout = Playout::new(true);
    let now = Instant::now();
    let mut sample = metrics::Network::default();
    sample.video.jitter_ms = Some(25.0);
    sample.sampled_at = Some(now);
    assert_eq!(playout.adjust(sample), Some(125));
    assert_eq!(playout.adjust(sample), None);
    sample.sampled_at = Some(now + Duration::from_secs(6));
    sample.video.jitter_ms = Some(1.0);
    assert_eq!(playout.adjust(sample), Some(117));
}

#[cfg(test)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gstreamer_moq_in_process_pipeline() -> Result<()> {
    use crate::{
        capture::Capture,
        display,
        media::{Broadcast, BroadcastOptions, PRESETS},
        preferences::VideoEncoder,
        quality::Quality,
    };

    gst::init()?;
    let real_capture = std::env::var_os("JANJINHA_TEST_REAL_CAPTURE").is_some();
    if !real_capture && gst::ElementFactory::find("vp8enc").is_none() {
        eprintln!("skipping gstreamer_moq_in_process_pipeline: vp8enc not found");
        return Ok(());
    }
    crate::moq::init_runtime(tokio::runtime::Handle::current());
    let log = Diagnostics::default();
    let display = display::list(!real_capture).remove(0);
    let source = Capture::prepare(display, None, &log).await?;
    let preset = PRESETS[0];
    // Broadcast/Viewer are synchronous APIs that `block_on` the MoQ runtime
    // (AGENTS.md invariant 6): drive them from a blocking thread, as the egui
    // thread does in the app, never from a runtime worker.
    tokio::task::spawn_blocking(move || -> Result<()> {
        let t0 = Instant::now();
        let mut broadcast = Broadcast::start(
            source,
            None,
            BroadcastOptions {
                id: uuid::Uuid::new_v4(),
                title: "Teste A · GStreamer + MoQ".into(),
                nick: "Transmissor".into(),
                quality: Quality::Preset(preset),
                performance: None,
                lan: true,
                hardware: real_capture,
                encoder: if real_capture {
                    VideoEncoder::Automatic
                } else {
                    VideoEncoder::Vp8
                },
                opus: Default::default(),
                revision: 0,
                preview: false,
                parallel: 1,
                camera_effects: Default::default(),
            },
            log.clone(),
        )?;
        let (_, offer) = broadcast.invite()?;
        let (mut viewer, answer) = Viewer::connect(
            Signal::decode(&offer, Kind::Offer)?,
            "Espectador".into(),
            egui::Context::default(),
            log,
        )?;
        viewer.set_visible(true);
        broadcast.answer(Signal::decode(&answer, Kind::Answer)?)?;
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut first_frame_ms = None;
        let mut frames_seen = 0u64;
        let sample_secs = std::env::var("JANJINHA_LOOPBACK_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(1)
            .clamp(1, 600);
        let mut end_at = deadline;
        loop {
            broadcast.monitor(1);
            viewer.poll()?;
            if viewer.frame()?.is_some() {
                frames_seen += 1;
                if first_frame_ms.is_none() {
                    first_frame_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
                    assert_eq!(viewer.video_size(), (preset.width, preset.height));
                    end_at = Instant::now() + Duration::from_secs(sample_secs);
                }
                if Instant::now() >= end_at {
                    let fps = frames_seen as f64 / sample_secs as f64;
                    println!(
                        "TESTE_A_GSTREAMER_MOQ first_frame_ms={:.2} frames={frames_seen} fps={fps:.1}",
                        first_frame_ms.unwrap_or(0.0)
                    );
                    return Ok(());
                }
            }
            anyhow::ensure!(
                first_frame_ms.is_some() || Instant::now() < deadline,
                "A recepção GStreamer + MoQ não entregou imagem."
            );
            std::thread::sleep(Duration::from_millis(16));
        }
    })
    .await?
}

impl Viewer {
    /// The subscription this viewer plays, to pass on to a friend.
    pub fn subscriber(&self) -> &Arc<SubscriberState> {
        &self.subscriber
    }

    pub fn connect(
        signal: Signal,
        nick: String,
        ui: egui::Context,
        log: Diagnostics,
    ) -> Result<(Self, String)> {
        let offer: MoqOffer = serde_json::from_str(&signal.sdp)
            .context("O convite contém dados de conexão MoQ inválidos.")?;
        let has_audio = offer.has_audio;
        let codec = offer.codec.clone();
        let pipeline = gst::Pipeline::builder().name("viewer").build();
        let playout = Playout::new(signal.lan);
        let playback = Arc::new(Playback::default());
        let id = signal.id.simple().to_string()[..8].to_owned();
        let network: metrics::SharedNetwork = Default::default();

        let (video, audio_src) =
            build_playback_branches(&pipeline, &offer, &playback, &ui, &log, &id)?;

        let video = Mutex::new(video);
        let v_pb = playback.clone();
        let v_log = log.clone();
        let a_src = audio_src.clone();

        let subscriber = moq::spawn_subscriber(
            offer,
            signal.lan,
            nick.clone(),
            log.clone(),
            network.clone(),
            decodable_formats(),
            SubscriberCallbacks {
                on_video: Arc::new(move |format, pts_ms, keyframe, payload| {
                    v_pb.compressed_frames.fetch_add(1, Relaxed);
                    if keyframe {
                        v_pb.keyframes.fetch_add(1, Relaxed);
                    }
                    let mut video = video.lock().unwrap_or_else(|e| e.into_inner());
                    match video.push(format, pts_ms, keyframe, payload) {
                        Ok(true) => {}
                        Ok(false) => {
                            v_pb.video_overruns.fetch_add(1, Relaxed);
                        }
                        Err(error) => v_log.warn(
                            "recepção",
                            format_args!(
                                "Falha ao trocar o decodificador para {} · {error:#}",
                                format.name()
                            ),
                        ),
                    }
                }),
                on_audio: Arc::new(move |pts_ms, payload| {
                    if let Some(src) = &a_src {
                        let mut buf = gst::Buffer::from_mut_slice(payload);
                        buf.get_mut()
                            .unwrap()
                            .set_pts(gst::ClockTime::from_mseconds(pts_ms));
                        let _ = src.push_buffer(buf);
                    }
                }),
            },
        )?;

        let mut viewer = Self {
            pipeline,
            subscriber,
            playback,
            id,
            last_state: None,
            last_stats: Instant::now(),
            video_waiting_since: None,
            disconnected_since: Some(Instant::now()),
            log,
            fps: 0,
            render_fps: 0,
            has_audio,
            audio_buffers: 0,
            audio_dbfs: None,
            skipped_frames: 0,
            network,
            playout,
        };
        viewer.log.info(
            "moq",
            format_args!(
                "amigo={} iniciando conexão QUIC/MoQ · codec={codec} · áudio={has_audio}",
                viewer.id,
            ),
        );
        viewer.pipeline.set_state(gst::State::Playing)?;
        let code = Signal {
            kind: Kind::Answer,
            sdp: serde_json::to_string(&MoqAnswer {
                viewer_id: signal.id,
            })?,
            nick: Some(nick),
            ..signal
        }
        .encode()?;
        viewer.poll()?;
        Ok((viewer, code))
    }

    pub fn frame(&self) -> Result<Option<egui::ColorImage>> {
        let sample = self.playback.frame.lock().unwrap().take();
        let frame = sample.as_ref().map(image).transpose()?;
        if frame.is_some() {
            self.playback.rendered.fetch_add(1, Relaxed);
        }
        Ok(frame)
    }

    pub fn set_visible(&self, visible: bool) {
        if self.playback.visible.swap(visible, Relaxed) != visible {
            if let Some((gate, _)) = &self.playback.video_output.lock().unwrap().elements {
                gate.set_property("drop", !visible);
            }
            if !visible {
                self.playback.frame.lock().unwrap().take();
            }
        }
    }

    pub fn set_viewport(&self, viewport: egui::ViewportId) {
        *self.playback.viewport.lock().unwrap() = viewport;
    }

    pub fn set_render_width(&self, pixels: f32) {
        if !pixels.is_finite() || pixels < 1.0 {
            return;
        }
        // Limit the RGBA conversion and texture upload to the size of the tile.
        // Coarse steps and a short debounce avoid rapid live GStreamer caps
        // renegotiation while dragging/resizing windows or PiP.
        let width = [384, 640, 960, 1280, 1920, 2560, 3840]
            .into_iter()
            .find(|&width| width as f32 >= pixels)
            .unwrap_or(3840);
        let mut video = self
            .playback
            .video_output
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if video.width == width {
            video.pending_width = None;
            return;
        }
        let now = Instant::now();
        match video.pending_width {
            Some((target, since)) if target == width => {
                if now.duration_since(since) >= Duration::from_millis(350) {
                    video.width = width;
                    video.pending_width = None;
                    video.resize();
                }
            }
            _ => {
                video.pending_width = Some((width, now));
            }
        }
    }

    pub fn set_volume(&self, volume: u32, muted: bool) {
        let mut output = self.playback.audio_output.lock().unwrap();
        output.gain = f64::from(volume) / 100.0;
        output.muted = muted;
        output.apply();
    }

    pub fn video_size(&self) -> (u32, u32) {
        let size = self.playback.size.load(Relaxed);
        ((size >> 32) as u32, size as u32)
    }

    pub fn buffer_ms(&self) -> u32 {
        self.playout.latency
    }

    pub fn receiving_video(&self) -> bool {
        self.subscriber.conn_state() == ConnState::Connected
            && self
                .playback
                .last_video_frame
                .try_lock()
                .is_ok_and(|latest| {
                    latest.is_some_and(|frame| frame.elapsed() <= Duration::from_secs(2))
                })
    }

    pub fn state(&self) -> &'static str {
        match self.subscriber.conn_state() {
            ConnState::Connected
                if self
                    .video_waiting_since
                    .is_some_and(|time| time.elapsed() >= Duration::from_secs(3)) =>
            {
                "Conectado · aguardando imagem"
            }
            ConnState::Connected => "Conectado",
            ConnState::Connecting => "Conectando…",
            ConnState::Disconnected => "Conexão interrompida",
            ConnState::Failed => "Conexão encerrada",
        }
    }

    pub fn poll(&mut self) -> Result<()> {
        if let Some(error) = self.playback.error.lock().unwrap().take() {
            bail!("{error}");
        }
        if let Some(bus) = self.pipeline.bus() {
            let mut latency_changed = false;
            for message in bus.iter() {
                match message.view() {
                    gst::MessageView::Error(error) => {
                        let source = error.src().map(|source| source.name()).unwrap_or_default();
                        let gst_error = error.error();
                        let debug = error.debug();
                        let flow = debug
                            .as_deref()
                            .and_then(|details| details.split_once("streaming stopped, reason "))
                            .and_then(|(_, reason)| reason.split_ascii_whitespace().next())
                            .unwrap_or("indisponível");
                        self.log.warn(
                            "recepção",
                            format_args!(
                                "amigo={} · elemento={source} · {gst_error} · domínio={:?} · fluxo={:?} · recurso={:?} · motivo={flow}",
                                self.id,
                                gst_error.domain(),
                                gst_error.kind::<gst::StreamError>(),
                                gst_error.kind::<gst::ResourceError>(),
                            ),
                        );
                        if matches!(source.as_str(), "playback_audio" | "playback_audio_queue") {
                            bail!("Falha na reprodução de áudio · {gst_error}");
                        }
                        bail!(
                            "A reprodução foi interrompida. Confira o estado da conexão e os codecs."
                        );
                    }
                    gst::MessageView::Eos(..) => bail!("A transmissão terminou."),
                    gst::MessageView::Warning(warning) => {
                        let source = warning.src().map(|src| src.name()).unwrap_or_default();
                        let error = warning.error();
                        self.log.warn(
                            "recepção",
                            format_args!(
                                "amigo={} · elemento={source} · domínio={:?} · {error}",
                                self.id,
                                error.domain(),
                            ),
                        );
                    }
                    gst::MessageView::Latency(..) => latency_changed = true,
                    _ => {}
                }
            }
            if latency_changed {
                self.pipeline.call_async(|pipeline| {
                    let _ = pipeline.recalculate_latency();
                });
            }
        }
        if let Some(error) = self.subscriber.error.lock().unwrap().take() {
            bail!("{error}");
        }
        let state = self.subscriber.conn_state();
        if self.last_state != Some(state) {
            if state == ConnState::Connected {
                self.last_stats = Instant::now();
            }
            self.log.info(
                "moq",
                format_args!("amigo={} recepção={}", self.id, state.label()),
            );
            self.last_state = Some(state);
        }
        if state == ConnState::Failed {
            bail!("A conexão MoQ/Iroh falhou.");
        }
        if state == ConnState::Connected {
            self.disconnected_since = None;
        } else if self
            .disconnected_since
            .get_or_insert_with(Instant::now)
            .elapsed()
            >= Duration::from_secs(35)
        {
            self.log.warn(
                "recepção",
                format_args!(
                    "amigo={} · tempo limite da mídia · estado={}",
                    self.id,
                    state.label()
                ),
            );
            bail!("A mídia MoQ não conectou em 35 segundos.");
        }
        let latency = self
            .network
            .try_lock()
            .ok()
            .and_then(|network| self.playout.adjust(*network));
        if let Some(latency) = latency {
            self.subscriber.buffer_ms.store(latency, Relaxed);
            if latency > crate::moq::BUFFER_KEYFRAME_THRESHOLD_MS {
                self.subscriber.request_keyframe();
            }
        }
        let elapsed = self.last_stats.elapsed();
        if elapsed >= Duration::from_secs(3) && state == ConnState::Connected {
            let count = self.playback.frames.swap(0, Relaxed);
            let compressed = self.playback.compressed_frames.swap(0, Relaxed);
            let keys = self.playback.keyframes.swap(0, Relaxed);
            let video_loss = self
                .network
                .try_lock()
                .ok()
                .and_then(|network| network.video.fraction_lost)
                .unwrap_or(0.0);
            if count == 0 || video_loss >= 0.02 {
                if count == 0 {
                    self.video_waiting_since.get_or_insert(self.last_stats);
                    self.log.warn(
                        "recepção",
                        format_args!(
                            "amigo={} · sem quadros decodificados · quadros MoQ={compressed} · quadros-chave={keys} · solicitando keyframe",
                            self.id,
                        ),
                    );
                } else {
                    self.video_waiting_since = None;
                }
                self.subscriber.request_keyframe();
            } else {
                self.video_waiting_since = None;
            }
            let rate = |count| (count as f64 / elapsed.as_secs_f64()).round() as u64;
            self.fps = rate(count);
            self.subscriber
                .decoded_fps
                .store(self.fps as u32, Relaxed);
            self.render_fps = rate(self.playback.rendered.swap(0, Relaxed));
            let audio = self.playback.audio.swap(0, Relaxed);
            self.audio_buffers = audio;
            let peak = self.playback.audio_peak.swap(0, Relaxed);
            self.audio_dbfs = (peak > 0).then(|| 20.0 * (f64::from(peak) / 32768.0).log10());
            self.skipped_frames = self.playback.replaced.swap(0, Relaxed);
            let level = self.audio_dbfs.map_or_else(
                || {
                    if self.has_audio {
                        "silêncio".to_owned()
                    } else {
                        "sem faixa de áudio".to_owned()
                    }
                },
                |db| format!("{db:.1} dBFS"),
            );
            let (width, height) = self.video_size();
            let audio_overruns = self.playback.audio_overruns.swap(0, Relaxed);
            let video_overruns = self.playback.video_overruns.swap(0, Relaxed);
            self.log.info(
                "recepção",
                format_args!(
                    "amigo={} · vídeo={width}×{height} a {} fps · MoQ={compressed} quadros ({keys} quadros-chave) · interface={} fps · quadros substituídos={} · fila de vídeo cheia={video_overruns} · áudio={audio} buffers · fila de áudio cheia={audio_overruns} · nível={level}",
                    self.id, self.fps, self.render_fps, self.skipped_frames,
                ),
            );
            self.last_stats = Instant::now();
        }
        Ok(())
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.subscriber.stop();
        let _ = self.pipeline.set_state(gst::State::Null);
        self.log.info(
            "recepção",
            format_args!("amigo={} recepção encerrada", self.id),
        );
    }
}

fn audio_branch(sink: &str) -> String {
    // Meter and adjust the Opus decoder's S16LE output. Convert after the
    // volume so the device can negotiate its own mix format and sample rate.
    let parser = if gst::ElementFactory::find("opusparse").is_some() {
        "opusparse ! "
    } else {
        ""
    };
    format!(
        "queue name=playback_audio_queue max-size-buffers=32 max-size-bytes=0 max-size-time=320000000 leaky=downstream ! \
         {parser}opusdec plc=true use-inband-fec=true ! volume name=playback_volume ! audioconvert ! audioresample ! {sink}"
    )
}

#[cfg(test)]
#[test]
fn playback_audio_negotiates_the_output_device_format() -> Result<()> {
    gst::init()?;
    if gst::ElementFactory::find("opusenc").is_none() {
        eprintln!("skipping playback_audio_negotiates_the_output_device_format: opusenc not found");
        return Ok(());
    }
    let audio = audio_branch(
        "audio/x-raw,format=F32LE,rate=44100,channels=1 ! fakesink name=device sync=false",
    );
    let pipeline = gst::parse::launch(&format!(
        "audiotestsrc is-live=true num-buffers=24 samplesperbuffer=480 ! \
         audio/x-raw,format=S16LE,rate=48000,channels=2 ! opusenc frame-size=10 ! {audio}"
    ))?
    .downcast::<gst::Pipeline>()
    .expect("audio playback test pipeline");
    let result = (|| -> Result<()> {
        pipeline.set_state(gst::State::Playing)?;
        let message = pipeline
            .bus()
            .unwrap()
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(5),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .context("The audio pipeline did not finish")?;
        if let gst::MessageView::Error(error) = message.view() {
            bail!(
                "Audio playback failed: {} · {:?}",
                error.error(),
                error.debug()
            );
        }
        let caps = pipeline
            .by_name("device")
            .unwrap()
            .static_pad("sink")
            .unwrap()
            .current_caps()
            .context("The output device did not negotiate audio")?;
        let pcm = caps.structure(0).unwrap();
        assert_eq!(pcm.get::<&str>("format")?, "F32LE");
        assert_eq!(pcm.get::<i32>("rate")?, 44_100);
        assert_eq!(pcm.get::<i32>("channels")?, 1);
        Ok(())
    })();
    pipeline.set_state(gst::State::Null)?;
    result
}

/// The decoder for `format` on this machine, hardware first: its pipeline
/// fragment (from the compressed stream to raw frames), its element name
/// for the log, and the caps of the compressed stream fed to it.
pub(crate) fn video_decoder(
    format: VideoFormat,
    width: i32,
    height: i32,
    fps: i32,
) -> Result<(&'static str, &'static str, gst::Caps)> {
    let have = |name: &str| gst::ElementFactory::find(name).is_some();
    let windows_gpu = |decoder: &str| cfg!(windows) && have(decoder) && have("d3d11download");
    let caps = |media_type: &str, stream_format: &str, alignment: &str| {
        gst::Caps::builder(media_type)
            .field("stream-format", stream_format)
            .field("alignment", alignment)
            .field("width", width)
            .field("height", height)
            .field("framerate", gst::Fraction::new(fps, 1))
            .build()
    };
    let (decode, decoder) = match format {
        VideoFormat::Vp8 if have("vp8dec") => {
            let caps = gst::Caps::builder("video/x-vp8")
                .field("width", width)
                .field("height", height)
                .field("framerate", gst::Fraction::new(fps, 1))
                .build();
            return Ok(("vp8dec", "vp8dec", caps));
        }
        VideoFormat::Vp8 => bail!("Decodificador VP8 indisponível."),
        VideoFormat::H264 if windows_gpu("d3d11h264dec") => {
            ("h264parse ! d3d11h264dec ! d3d11download", "d3d11h264dec")
        }
        VideoFormat::H264 if have("avdec_h264") => ("h264parse ! avdec_h264", "avdec_h264"),
        VideoFormat::H264 if have("openh264dec") => ("h264parse ! openh264dec", "openh264dec"),
        VideoFormat::H264 => bail!(
            "Decodificador H.264 indisponível. Use o pacote do Janjinha ou instale o plugin H.264 do GStreamer."
        ),
        VideoFormat::H265 if windows_gpu("d3d11h265dec") => {
            ("h265parse ! d3d11h265dec ! d3d11download", "d3d11h265dec")
        }
        VideoFormat::H265 if cfg!(target_os = "linux") && have("vah265dec") => {
            ("h265parse ! vah265dec", "vah265dec")
        }
        VideoFormat::H265 if have("avdec_h265") => ("h265parse ! avdec_h265", "avdec_h265"),
        VideoFormat::H265 => bail!("Decodificador H.265 indisponível."),
        VideoFormat::Av1 if windows_gpu("d3d11av1dec") => {
            ("av1parse ! d3d11av1dec ! d3d11download", "d3d11av1dec")
        }
        VideoFormat::Av1 if cfg!(target_os = "linux") && have("vaav1dec") => {
            ("av1parse ! vaav1dec", "vaav1dec")
        }
        VideoFormat::Av1 if have("dav1ddec") => ("av1parse ! dav1ddec", "dav1ddec"),
        VideoFormat::Av1 => bail!("Decodificador AV1 indisponível."),
    };
    let parser = decode.split_whitespace().next().unwrap_or_default();
    ensure!(have(parser), "{parser} indisponível.");
    let caps = match format {
        VideoFormat::H264 => caps("video/x-h264", "byte-stream", "au"),
        VideoFormat::H265 => caps("video/x-h265", "byte-stream", "au"),
        VideoFormat::Av1 => caps("video/x-av1", "obu-stream", "tu"),
        VideoFormat::Vp8 => unreachable!("VP8 returned above"),
    };
    Ok((decode, decoder, caps))
}

/// Formats this machine can decode, most efficient first: what a viewer
/// tells a broadcast when it subscribes.
pub(crate) fn decodable_formats() -> Vec<VideoFormat> {
    VideoFormat::ALL
        .into_iter()
        .filter(|&format| video_decoder(format, 1280, 720, 60).is_ok())
        .collect()
}

/// The part of the video branch that depends on the broadcast's format:
/// the MoQ input, the decode queue and the decoder.
struct VideoInput {
    format: VideoFormat,
    bin: gst::Bin,
    src: gst_app::AppSrc,
    queue: gst::Element,
    gate: DecodeGate,
}

/// Feeds a broadcast's video frames to a decoder for their format. A
/// broadcast changes codec when its viewers change (an older viewer joins,
/// or the last one leaves) and starts the new format with a keyframe: the
/// decode chain is rebuilt there, and the decoded pictures keep flowing to
/// the same output.
struct VideoReceiver {
    container: gst::Bin,
    output: gst::Pad,
    /// Width, height and frame rate the offer announced.
    size: (i32, i32, i32),
    playback: Weak<Playback>,
    log: Diagnostics,
    peer: String,
    input: Option<VideoInput>,
}

impl VideoReceiver {
    /// A receiver decoding `format` into `output`, a sink pad in `container`.
    fn new(
        container: &gst::Bin,
        output: gst::Pad,
        format: VideoFormat,
        size: (i32, i32, i32),
        playback: &Arc<Playback>,
        log: Diagnostics,
        peer: &str,
    ) -> Result<Self> {
        let mut receiver = Self {
            container: container.clone(),
            output,
            size,
            playback: Arc::downgrade(playback),
            log,
            peer: peer.to_owned(),
            input: None,
        };
        receiver.decode(format)?;
        Ok(receiver)
    }

    /// Queues a frame for decoding; `Ok(false)` when the decoder's backlog
    /// made it drop the frame. A frame in another format than the decoder's
    /// waits for the keyframe that starts that format.
    fn push(
        &mut self,
        format: VideoFormat,
        pts_ms: u64,
        keyframe: bool,
        payload: Vec<u8>,
    ) -> Result<bool> {
        if self
            .input
            .as_ref()
            .is_none_or(|input| input.format != format)
        {
            if !keyframe {
                return Ok(true);
            }
            self.decode(format)?;
        }
        let Some(input) = self.input.as_mut() else {
            return Ok(true);
        };
        let backlog = Duration::from_nanos(input.queue.property::<u64>("current-level-time"));
        if !input.gate.admit(keyframe, backlog) {
            return Ok(false);
        }
        let mut buffer = gst::Buffer::from_mut_slice(payload);
        {
            let buffer = buffer.get_mut().unwrap();
            buffer.set_pts(gst::ClockTime::from_mseconds(pts_ms));
            if !keyframe {
                buffer.set_flags(gst::BufferFlags::DELTA_UNIT);
            }
        }
        let _ = input.src.push_buffer(buffer);
        Ok(true)
    }

    /// Replaces the decode chain with one for `format`.
    fn decode(&mut self, format: VideoFormat) -> Result<()> {
        let (width, height, fps) = self.size;
        let (decode, decoder, caps) = video_decoder(format, width, height, fps)?;
        let bin = gst::parse::bin_from_description(
            &format!(
                "appsrc name=video_src is-live=true format=time do-timestamp=false ! \
                 queue name=playback_video_queue max-size-buffers=256 max-size-bytes=0 max-size-time=2000000000 leaky=downstream ! \
                 {decode}"
            ),
            true,
        )
        .context("Falha ao preparar a reprodução de vídeo.")?;
        let src = bin
            .by_name("video_src")
            .and_downcast::<gst_app::AppSrc>()
            .context("Entrada de vídeo MoQ indisponível.")?;
        src.set_caps(Some(&caps));
        let queue = bin
            .by_name("playback_video_queue")
            .context("Fila de reprodução indisponível.")?;
        count_overruns(&queue, self.playback.clone(), false);
        if let Some(previous) = self.input.take() {
            self.remove(previous)?;
        }
        self.container.add(&bin)?;
        bin.static_pad("src")
            .context("Saída do decodificador indisponível.")?
            .link(&self.output)?;
        bin.sync_state_with_parent()?;
        self.log.info(
            "recepção",
            format_args!("amigo={} · decodificador={decoder}", self.peer),
        );
        self.input = Some(VideoInput {
            format,
            bin,
            src,
            queue,
            gate: DecodeGate::new(MAX_DECODE_BACKLOG),
        });
        Ok(())
    }

    /// Takes a decode chain out of the running pipeline.
    fn remove(&self, input: VideoInput) -> Result<()> {
        let src = input
            .bin
            .static_pad("src")
            .context("Saída do decodificador indisponível.")?;
        // Holds its frames while it is unlinked (a frame reaching an unlinked
        // pad is an error that stops the stream); shutting it down releases
        // them.
        src.add_probe(gst::PadProbeType::BLOCK_DOWNSTREAM, |_, _| {
            gst::PadProbeReturn::Ok
        });
        src.unlink(&self.output)?;
        input.bin.set_state(gst::State::Null)?;
        self.container.remove(&input.bin)?;
        Ok(())
    }
}

/// Where decoded video goes, whatever its format: the gate that drops it
/// while the tile is hidden, scaling to the tile, and the frames for the
/// interface. Its sink pad takes the decoder's output.
fn video_output() -> Result<gst::Bin> {
    gst::parse::bin_from_description(
        "valve name=video_gate drop=true drop-mode=forward-sticky-events ! \
         queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
         videoconvertscale ! capsfilter name=video_size ! \
         appsink name=frames sync=false async=false max-buffers=1 drop=true enable-last-sample=false wait-on-eos=false",
        true,
    )
    .context("Falha ao preparar a reprodução de vídeo.")
}

fn build_playback_branches(
    pipeline: &gst::Pipeline,
    offer: &MoqOffer,
    output: &Arc<Playback>,
    ui: &egui::Context,
    log: &Diagnostics,
    peer: &str,
) -> Result<(VideoReceiver, Option<gst_app::AppSrc>)> {
    let format = VideoFormat::from_name(&offer.codec)
        .context("O convite trouxe um codec de mídia incompatível.")?;
    let video_bin = video_output()?;
    pipeline.add(&video_bin)?;
    wire_playback_probes(&video_bin, false, output, ui, log, peer)?;
    let video = VideoReceiver::new(
        pipeline.upcast_ref(),
        video_bin
            .static_pad("sink")
            .context("Entrada de vídeo indisponível.")?,
        format,
        (
            offer.width.max(1) as i32,
            offer.height.max(1) as i32,
            offer.fps.max(1) as i32,
        ),
        output,
        log.clone(),
        peer,
    )?;

    let audio_src = if offer.has_audio {
        let sink = if cfg!(windows) {
            "wasapi2sink name=playback_audio async=false sync=false provide-clock=false low-latency=false buffer-time=100000 latency-time=20000"
        } else {
            "pulsesink name=playback_audio async=false sync=false buffer-time=80000 latency-time=20000"
        };
        let audio_desc = format!(
            "appsrc name=audio_src is-live=true format=time do-timestamp=false ! {}",
            audio_branch(sink)
        );
        let audio_bin = gst::parse::bin_from_description(&audio_desc, false)
            .context("Falha ao preparar a reprodução de áudio.")?;
        pipeline.add(&audio_bin)?;
        let src = audio_bin
            .by_name("audio_src")
            .and_downcast::<gst_app::AppSrc>()
            .context("Entrada de áudio MoQ indisponível.")?;
        let audio_caps = gst::Caps::builder("audio/x-opus")
            .field("rate", 48_000i32)
            .field("channels", 2i32)
            .field("channel-mapping-family", 0i32)
            .build();
        src.set_caps(Some(&audio_caps));
        wire_playback_probes(&audio_bin, true, output, ui, log, peer)?;
        Some(src)
    } else {
        None
    };

    Ok((video, audio_src))
}

/// Counts the times `queue`, a playback queue, overflows.
fn count_overruns(queue: &gst::Element, playback: Weak<Playback>, audio_branch: bool) {
    queue.connect("overrun", false, move |_| {
        if let Some(counters) = playback.upgrade() {
            let overruns = if audio_branch {
                &counters.audio_overruns
            } else {
                &counters.video_overruns
            };
            overruns.fetch_add(1, Relaxed);
        }
        None
    });
}

fn wire_playback_probes(
    bin: &gst::Bin,
    audio_branch: bool,
    output: &Arc<Playback>,
    ui: &egui::Context,
    log: &Diagnostics,
    peer: &str,
) -> Result<()> {
    if audio_branch {
        let queue = bin
            .by_name("playback_audio_queue")
            .context("Fila de reprodução indisponível.")?;
        count_overruns(&queue, Arc::downgrade(output), true);
    }
    for (name, label) in [
        ("playback_audio", "saída de áudio"),
        ("video_gate", "vídeo decodificado"),
        ("frames", "vídeo para a interface"),
    ] {
        if let Some(sink) = bin
            .by_name(name)
            .and_then(|element| element.static_pad("sink"))
        {
            let log = log.clone();
            let peer = peer.to_owned();
            sink.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if let Some(gst::EventView::Caps(event)) = info.event().map(|event| event.view()) {
                    log.info(
                        "recepção",
                        format_args!("amigo={peer} · {label} · {}", event.caps()),
                    );
                }
                gst::PadProbeReturn::Ok
            });
        }
    }
    if let Some(sink) = bin.by_name("frames").and_downcast::<gst_app::AppSink>() {
        let gate = bin
            .by_name("video_gate")
            .context("Controle de vídeo indisponível.")?;
        let filter = bin
            .by_name("video_size")
            .context("Ajuste de vídeo indisponível.")?;
        let counters = Arc::downgrade(output);
        gate.static_pad("sink")
            .context("Entrada de vídeo indisponível.")?
            .add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
                let Some(counters) = counters.upgrade() else {
                    return gst::PadProbeReturn::Ok;
                };
                if let Some(caps) = pad.current_caps() {
                    if let Some(format) = caps.structure(0) {
                        if let (Ok(width), Ok(height)) =
                            (format.get::<i32>("width"), format.get::<i32>("height"))
                        {
                            counters
                                .size
                                .store(((width as u64) << 32) | (height as u64), Relaxed);
                        }
                    }
                }
                if let Ok(mut latest) = counters.last_video_frame.lock() {
                    *latest = Some(Instant::now());
                }
                counters.frames.fetch_add(1, Relaxed);
                gst::PadProbeReturn::Ok
            });
        {
            let mut video = output.video_output.lock().unwrap();
            gate.set_property("drop", !output.visible.load(Relaxed));
            video.elements = Some((gate, filter));
            video.resize();
        }
        let output = output.clone();
        let ui = ui.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if output.visible.load(Relaxed) {
                        if output
                            .frame
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .replace(sample)
                            .is_some()
                        {
                            output.replaced.fetch_add(1, Relaxed);
                        }
                        let viewport = *output.viewport.lock().unwrap_or_else(|e| e.into_inner());
                        ui.request_repaint_of(viewport);
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
    } else {
        let element = bin
            .by_name("playback_volume")
            .context("Controle de volume indisponível.")?;
        let meter = element
            .static_pad("src")
            .context("Medidor de áudio indisponível.")?;
        {
            let mut audio = output.audio_output.lock().unwrap();
            audio.element = Some(element);
            audio.apply();
        }
        let output = output.clone();
        meter.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            output.audio.fetch_add(1, Relaxed);
            if let Some(samples) = info.buffer().and_then(|buffer| buffer.map_readable().ok()) {
                let peak = samples
                    .as_slice()
                    .chunks_exact(2)
                    .map(|sample| i16::from_le_bytes([sample[0], sample[1]]).unsigned_abs())
                    .max()
                    .unwrap_or(0);
                output.audio_peak.fetch_max(u32::from(peak), Relaxed);
            }
            gst::PadProbeReturn::Ok
        });
    }
    Ok(())
}

pub(crate) fn image(sample: &gst::Sample) -> Result<egui::ColorImage> {
    let caps = sample.caps().context("Formato de vídeo indisponível.")?;
    let info = gst_video::VideoInfo::from_caps(caps)?;
    let buffer = sample.buffer().context("Quadro de vídeo vazio.")?;
    let frame = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info)?;
    let data = frame.plane_data(0)?;
    let size = [frame.width() as usize, frame.height() as usize];
    let row_bytes = size[0] * 4;
    let stride =
        usize::try_from(frame.plane_stride()[0]).context("Formato de imagem incompatível.")?;
    if stride == row_bytes {
        let pixels = data
            .get(..row_bytes * size[1])
            .context("Quadro de vídeo incompleto.")?;
        return Ok(egui::ColorImage::from_rgba_premultiplied(size, pixels));
    }
    let mut pixels = Vec::with_capacity(row_bytes * size[1]);
    for row in 0..size[1] {
        let start = row * stride;
        pixels.extend_from_slice(
            data.get(start..start + row_bytes)
                .context("Quadro de vídeo incompleto.")?,
        );
    }
    Ok(egui::ColorImage::from_rgba_premultiplied(size, &pixels))
}

#[cfg(test)]
#[test]
fn h264_appsrc_negotiates_without_capsfilter_error() -> Result<()> {
    gst::init()?;
    let encoder = if gst::ElementFactory::find("openh264enc").is_some() {
        "openh264enc usage-type=screen gop-size=5"
    } else if gst::ElementFactory::find("x264enc").is_some() {
        "x264enc tune=zerolatency speed-preset=ultrafast key-int-max=5"
    } else {
        eprintln!("skipping h264_appsrc_negotiates_without_capsfilter_error: no H.264 encoder");
        return Ok(());
    };
    if gst::ElementFactory::find("h264parse").is_none() {
        eprintln!("skipping h264_appsrc_negotiates_without_capsfilter_error: h264parse missing");
        return Ok(());
    }

    let rx_pipeline = gst::parse::launch(
        "appsrc name=video_src is-live=true format=time do-timestamp=false ! \
         queue name=playback_video_queue ! \
         h264parse ! \
         fakesink name=out sync=false async=false",
    )?
    .downcast::<gst::Pipeline>()
    .unwrap();
    let video_src = rx_pipeline
        .by_name("video_src")
        .and_downcast::<gst_app::AppSrc>()
        .unwrap();
    let video_caps = gst::Caps::builder("video/x-h264")
        .field("stream-format", "byte-stream")
        .field("alignment", "au")
        .field("width", 320i32)
        .field("height", 240i32)
        .field("framerate", gst::Fraction::new(30, 1))
        .build();
    video_src.set_caps(Some(&video_caps));
    rx_pipeline.set_state(gst::State::Playing)?;

    let tx_pipeline = gst::parse::launch(&format!(
        "videotestsrc num-buffers=8 ! video/x-raw,format=I420,width=320,height=240,framerate=30/1 ! \
         {encoder} ! h264parse config-interval=-1 ! \
         video/x-h264,stream-format=byte-stream,alignment=au ! \
         appsink name=enc_out sync=false async=false"
    ))?
    .downcast::<gst::Pipeline>()
    .unwrap();
    let enc_out = tx_pipeline
        .by_name("enc_out")
        .and_downcast::<gst_app::AppSink>()
        .unwrap();
    tx_pipeline.set_state(gst::State::Playing)?;

    let mut pushed = 0usize;
    while let Ok(sample) = enc_out.pull_sample() {
        if let Some(buf) = sample.buffer() {
            let copy = buf.copy_deep()?;
            assert_eq!(video_src.push_buffer(copy), Ok(gst::FlowSuccess::Ok));
            pushed += 1;
        }
    }
    let _ = video_src.end_of_stream();
    let bus = rx_pipeline.bus().unwrap();
    let msg = bus
        .timed_pop_filtered(
            gst::ClockTime::from_seconds(5),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        )
        .context("Timeout waiting for rx_pipeline EOS")?;
    if let gst::MessageView::Error(err) = msg.view() {
        bail!("rx_pipeline error: {} ({:?})", err.error(), err.debug());
    }
    let _ = tx_pipeline.set_state(gst::State::Null);
    let _ = rx_pipeline.set_state(gst::State::Null);
    assert!(pushed >= 5);
    Ok(())
}

/// A broadcast changes codec when its viewers change (an older viewer
/// joins, or the last one leaves), starting the new format with a
/// keyframe: the viewer rebuilds its decoder there and keeps showing
/// pictures, before and after the switch.
#[cfg(test)]
#[test]
fn a_viewer_keeps_showing_pictures_when_the_broadcast_switches_codec() -> Result<()> {
    use crate::media::{
        PRESETS, is_video_keyframe,
        tests::{encoded_frames, test_encoders},
    };
    gst::init()?;
    let preset = PRESETS[0];
    let (width, height, fps) = (preset.width as i32, preset.height as i32, preset.fps as i32);
    let mut runs = Vec::new();
    for format in [VideoFormat::H264, VideoFormat::H265] {
        let Some(encoder) = test_encoders(format, preset).into_iter().next() else {
            eprintln!("skipping: no {} encoder", format.name());
            return Ok(());
        };
        if video_decoder(format, width, height, fps).is_err() {
            eprintln!("skipping: no {} decoder", format.name());
            return Ok(());
        }
        runs.push((format, encoded_frames(&encoder, preset)?));
    }

    let pipeline = gst::Pipeline::new();
    let output = video_output()?;
    pipeline.add(&output)?;
    let decoded = Arc::new(Mutex::new(Vec::<u64>::new()));
    let shown = decoded.clone();
    output
        .by_name("video_gate")
        .and_then(|gate| gate.static_pad("sink"))
        .context("video gate")?
        .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if let Some(pts) = info.buffer().and_then(|buffer| buffer.pts()) {
                shown.lock().unwrap().push(pts.mseconds());
            }
            gst::PadProbeReturn::Ok
        });
    let mut receiver = VideoReceiver::new(
        pipeline.upcast_ref(),
        output.static_pad("sink").context("video output")?,
        VideoFormat::H264,
        (width, height, fps),
        &Arc::new(Playback::default()),
        Diagnostics::default(),
        "teste",
    )?;
    pipeline.set_state(gst::State::Playing)?;

    // The H.265 run comes 10 s after the H.264 one, each from its start
    // (encoders offset their timestamps).
    let mut pushed = 0;
    for (run, (format, frames)) in runs.iter().enumerate() {
        let start = frames[0].pts().map_or(0, |pts| pts.mseconds());
        for (index, frame) in frames.iter().enumerate() {
            let pts_ms = run as u64 * 10_000 + frame.pts().map_or(0, |pts| pts.mseconds()) - start;
            let payload = frame.map_readable()?.as_slice().to_vec();
            receiver.push(*format, pts_ms, is_video_keyframe(frame), payload)?;
            pushed += 1;
            if run == 1 && index == 0 {
                // A late delta of the previous format, from the group the
                // switch cut: it must not take the decoder back.
                let (previous, frames) = &runs[0];
                let late = frames.last().context("no frames")?;
                let payload = late.map_readable()?.as_slice().to_vec();
                receiver.push(*previous, 9_999, false, payload)?;
            }
            // A live stream comes no faster than the decoder keeps up.
            let deadline = Instant::now() + Duration::from_secs(2);
            while decoded.lock().unwrap().len() + 8 < pushed && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
    std::thread::sleep(Duration::from_millis(500));
    let error = pipeline
        .bus()
        .context("bus")?
        .pop_filtered(&[gst::MessageType::Error]);
    pipeline.set_state(gst::State::Null)?;
    if let Some(gst::MessageView::Error(error)) = error.as_ref().map(|message| message.view()) {
        bail!("{}: {:?}", error.error(), error.debug());
    }

    let decoded = decoded.lock().unwrap();
    let before = decoded.iter().filter(|&&pts| pts < 10_000).count();
    let after = decoded.len() - before;
    for ((format, frames), shown) in runs.iter().zip([before, after]) {
        assert!(
            shown * 10 >= frames.len() * 9,
            "{shown} of {} {} frames shown",
            frames.len(),
            format.name()
        );
    }
    Ok(())
}
