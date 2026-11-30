use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use eframe::egui;
use gst::prelude::*;
use gst_video::prelude::*;
use gst_webrtc::{
    WebRTCICEConnectionState, WebRTCKind, WebRTCPeerConnectionState, WebRTCRTPTransceiver,
    WebRTCSDPType, WebRTCSessionDescription,
};

use crate::{
    diagnostics::Diagnostics,
    media::{self, rtc_request},
    metrics,
    signal::{Kind, Signal},
};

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
    rtc: gst::Element,
    playback: Arc<Playback>,
    id: String,
    last_state: Option<(WebRTCPeerConnectionState, WebRTCICEConnectionState)>,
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
#[tokio::test]
async fn vp8_receiver_decodes_video_over_webrtc() -> Result<()> {
    use crate::{
        capture::Capture,
        display,
        media::{Broadcast, BroadcastOptions, PRESETS},
        preferences::VideoEncoder,
        quality::Quality,
    };

    gst::init()?;
    let log = Diagnostics::default();
    let display = display::list(true).remove(0);
    let source = Capture::prepare(display, None, &log).await?;
    let preset = PRESETS[0];
    let mut broadcast = Broadcast::start(
        source,
        None,
        BroadcastOptions {
            id: uuid::Uuid::new_v4(),
            title: "Padrão de teste".into(),
            nick: "Transmissor".into(),
            quality: Quality::Preset(preset),
            performance: None,
            lan: true,
            hardware: false,
            encoder: VideoEncoder::Vp8,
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
    loop {
        broadcast.monitor(1);
        viewer.poll()?;
        if viewer.frame()?.is_some() {
            assert_eq!(viewer.video_size(), (preset.width, preset.height));
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "A recepção VP8 não entregou imagem."
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

impl Viewer {
    pub fn connect(
        signal: Signal,
        nick: String,
        ui: egui::Context,
        log: Diagnostics,
    ) -> Result<(Self, String)> {
        let sdp = gst_sdp::SDPMessage::parse_buffer(signal.sdp.as_bytes())
            .context("O convite contém dados de conexão inválidos.")?;
        let has_audio = sdp.medias().any(|media| media.media() == Some("audio"));
        let description = WebRTCSessionDescription::new(WebRTCSDPType::Offer, sdp);
        let pipeline = gst::Pipeline::builder().name("viewer").build();
        let playout = Playout::new(signal.lan);
        let rtc = gst::ElementFactory::make("webrtcbin")
            .property_from_str("bundle-policy", "max-bundle")
            .property("latency", playout.latency)
            .build()?;
        if let Some(rtpbin) = rtc
            .downcast_ref::<gst::Bin>()
            .and_then(|bin| bin.by_name("rtpbin"))
        {
            rtpbin.set_property("drop-on-latency", signal.lan);
        }
        // The viewer starts ICE before the answer has been pasted on the host.
        // Keep the libnice agent available during that manual exchange.
        let ice = rtc.property::<gst::glib::Object>("ice-agent");
        if ice.has_property("agent") {
            let agent = ice.property::<gst::glib::Object>("agent");
            if agent.has_property("idle-timeout") {
                agent.set_property("idle-timeout", 60_000_u32);
            }
        }
        media::configure_ice(&rtc, signal.lan, &log);
        pipeline.add(&rtc)?;

        let playback = Arc::new(Playback::default());
        let weak = pipeline.downgrade();
        let output = playback.clone();
        let id = signal.id.simple().to_string()[..8].to_owned();
        let receive_log = log.clone();
        let peer = id.clone();
        rtc.connect("on-new-transceiver", false, |values| {
            if let Ok(media) = values[1].get::<WebRTCRTPTransceiver>()
                && media.kind() != WebRTCKind::Audio
            {
                media.set_property("do-nack", true);
            }
            None
        });
        rtc.connect_pad_added(move |_, pad| {
            if pad.direction() != gst::PadDirection::Src {
                return;
            }
            if let Some(pipeline) = weak.upgrade() {
                if let Err(error) = attach(&pipeline, pad, &output, &ui, &receive_log, &peer) {
                    receive_log.warn(
                        "recepção",
                        format_args!(
                            "amigo={peer} · conexão de {} ao receptor: {error:#}",
                            pad.name(),
                        ),
                    );
                    *output.error.lock().unwrap() = Some(format!("{error:#}"));
                }
            }
        });
        let mut viewer = Self {
            pipeline,
            rtc,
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
            network: Default::default(),
            playout,
        };
        viewer.log.info(
            "recepção",
            format_args!(
                "amigo={} buffer WebRTC inicial={} ms · áudio negociado={has_audio}",
                viewer.id, viewer.playout.latency,
            ),
        );
        viewer.pipeline.set_state(gst::State::Playing)?;
        metrics::report_candidates(
            "convite recebido",
            &viewer.id,
            &signal.sdp,
            signal.lan,
            &viewer.log,
        );
        rtc_request(&viewer.rtc, "set-remote-description", &description)?;
        let reply = rtc_request(&viewer.rtc, "create-answer", &None::<gst::Structure>)?
            .context("O WebRTC não gerou a resposta.")?;
        let answer = reply.get::<WebRTCSessionDescription>("answer")?;
        rtc_request(&viewer.rtc, "set-local-description", &answer)?;
        let sdp = media::local_sdp(&viewer.rtc, signal.lan)?;
        metrics::report_candidates("resposta", &viewer.id, &sdp, signal.lan, &viewer.log);
        let code = Signal {
            kind: Kind::Answer,
            sdp,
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
        self.rtc
            .property::<WebRTCPeerConnectionState>("connection-state")
            == WebRTCPeerConnectionState::Connected
            && self
                .playback
                .last_video_frame
                .try_lock()
                .is_ok_and(|latest| {
                    latest.is_some_and(|frame| frame.elapsed() <= Duration::from_secs(2))
                })
    }

    pub fn state(&self) -> &'static str {
        use WebRTCPeerConnectionState::*;
        match self
            .rtc
            .property::<WebRTCPeerConnectionState>("connection-state")
        {
            Connected
                if self
                    .video_waiting_since
                    .is_some_and(|time| time.elapsed() >= Duration::from_secs(3)) =>
            {
                "Conectado · aguardando imagem"
            }
            Connected => "Conectado",
            Connecting => "Conectando…",
            Disconnected => "Conexão interrompida",
            Failed | Closed => "Conexão encerrada",
            _ => "Aguardando o transmissor aceitar a resposta",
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
        let state = self
            .rtc
            .property::<WebRTCPeerConnectionState>("connection-state");
        let ice = self
            .rtc
            .property::<WebRTCICEConnectionState>("ice-connection-state");
        if self.last_state != Some((state, ice)) {
            if state == WebRTCPeerConnectionState::Connected
                && self
                    .last_state
                    .is_none_or(|(previous, _)| previous != state)
            {
                self.last_stats = Instant::now();
            }
            self.log.info(
                "webrtc",
                format_args!("amigo={} recepção={state:?} · ICE={ice:?}", self.id),
            );
            self.last_state = Some((state, ice));
        }
        if ice == WebRTCICEConnectionState::Failed
            || matches!(
                state,
                WebRTCPeerConnectionState::Failed | WebRTCPeerConnectionState::Closed
            )
        {
            bail!(
                "A conexão de mídia (ICE) falhou. Se a rede bloquear a conexão direta, configure TURN."
            );
        }
        if state == WebRTCPeerConnectionState::Connected {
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
                    "amigo={} · tempo limite da mídia · estado={state:?} · ICE={ice:?}",
                    self.id
                ),
            );
            bail!("A mídia não conectou em 35 segundos. Confira a rede ou configure TURN.");
        }
        let latency = self
            .network
            .try_lock()
            .ok()
            .and_then(|network| self.playout.adjust(*network));
        if let Some(latency) = latency {
            self.rtc.set_property("latency", latency);
            self.pipeline.call_async(|pipeline| {
                let _ = pipeline.recalculate_latency();
            });
            self.log.info(
                "recepção",
                format_args!("amigo={} buffer WebRTC ajustado para {latency} ms", self.id,),
            );
        }
        let elapsed = self.last_stats.elapsed();
        if elapsed >= Duration::from_secs(3) && state == WebRTCPeerConnectionState::Connected {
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
                } else {
                    self.video_waiting_since = None;
                }
                let feedback = self
                    .playback
                    .video_feedback
                    .try_lock()
                    .ok()
                    .and_then(|pad| pad.clone());
                if let Some(pad) = feedback {
                    let requested = pad.push_event(
                        gst_video::UpstreamForceKeyUnitEvent::builder()
                            .all_headers(true)
                            .build(),
                    );
                    if count == 0 {
                        self.log.warn(
                            "recepção",
                            format_args!(
                                "amigo={} · sem quadros decodificados · quadros após RTP={compressed} · quadros-chave={keys} · pedido de quadro-chave aceito={requested}",
                                self.id,
                            ),
                        );
                    }
                }
            } else {
                self.video_waiting_since = None;
            }
            let rate = |count| (count as f64 / elapsed.as_secs_f64()).round() as u64;
            self.fps = rate(count);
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
                    "amigo={} · vídeo={width}×{height} a {} fps · após RTP={compressed} quadros ({keys} quadros-chave) · interface={} fps · quadros substituídos={} · fila de vídeo cheia={video_overruns} · áudio={audio} buffers · fila de áudio cheia={audio_overruns} · nível={level}",
                    self.id, self.fps, self.render_fps, self.skipped_frames,
                ),
            );
            metrics::poll_network(
                &self.rtc,
                self.id.clone(),
                self.log.clone(),
                self.network.clone(),
                true,
            );
            self.last_stats = Instant::now();
        }
        Ok(())
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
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
    format!(
        "queue name=playback_audio_queue max-size-buffers=32 max-size-bytes=0 max-size-time=320000000 leaky=downstream ! \
         rtpopusdepay ! opusdec plc=true use-inband-fec=true ! volume name=playback_volume ! audioconvert ! audioresample ! {sink}"
    )
}

#[cfg(test)]
#[test]
fn playback_audio_negotiates_the_output_device_format() -> Result<()> {
    gst::init()?;
    let audio = audio_branch(
        "audio/x-raw,format=F32LE,rate=44100,channels=1 ! fakesink name=device sync=false",
    );
    let pipeline = gst::parse::launch(&format!(
        "audiotestsrc is-live=true num-buffers=24 samplesperbuffer=480 ! \
         audio/x-raw,format=S16LE,rate=48000,channels=2 ! opusenc frame-size=10 ! rtpopuspay ! {audio}"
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

fn attach(
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
    output: &Arc<Playback>,
    ui: &egui::Context,
    log: &Diagnostics,
    peer: &str,
) -> Result<()> {
    let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
    let format = caps
        .structure(0)
        .context("O fluxo recebido não informou o formato.")?;
    let codec = format
        .get::<String>("encoding-name")
        .context("O fluxo recebido não informou o codec.")?;
    log.info(
        "recepção",
        format_args!(
            "amigo={peer} · faixa RTP={} · codec={codec} · payload={:?} · clock={:?} Hz",
            pad.name(),
            format.get::<i32>("payload").ok(),
            format.get::<i32>("clock-rate").ok(),
        ),
    );
    let branch = if codec == "OPUS" {
        let sink = if cfg!(windows) {
            // RTP is already paced by the jitter buffer. Keep the device
            // ring buffer independent of the timestamp and clock of the video.
            "wasapi2sink name=playback_audio async=false sync=false provide-clock=false low-latency=false buffer-time=100000 latency-time=20000"
        } else {
            // RTP has already been paced by the WebRTC jitter buffer. Write PCM
            // into the PulseAudio/PipeWire sink as it arrives.
            "pulsesink name=playback_audio async=false sync=false buffer-time=80000 latency-time=20000"
        };
        audio_branch(sink)
    } else {
        let (decode, decoder_name) = match codec.as_str() {
            "VP8" => ("rtpvp8depay name=playback_depay ! vp8dec", "vp8dec"),
            "H264"
                if cfg!(windows)
                    && gst::ElementFactory::find("d3d11h264dec").is_some()
                    && gst::ElementFactory::find("d3d11download").is_some() =>
            {
                (
                    "rtph264depay name=playback_depay ! video/x-h264,alignment=au ! h264parse name=playback_parse ! d3d11h264dec ! d3d11download",
                    "d3d11h264dec",
                )
            }
            "H264" if gst::ElementFactory::find("avdec_h264").is_some() => (
                "rtph264depay name=playback_depay ! video/x-h264,alignment=au ! h264parse name=playback_parse ! avdec_h264",
                "avdec_h264",
            ),
            "H264" if gst::ElementFactory::find("openh264dec").is_some() => (
                "rtph264depay name=playback_depay ! video/x-h264,alignment=au ! h264parse name=playback_parse ! openh264dec",
                "openh264dec",
            ),
            "H264" => bail!(
                "Decodificador H.264 indisponível. Use o pacote do Janjinha ou instale o plugin H.264 do GStreamer."
            ),
            _ => bail!("O convite trouxe um codec de mídia incompatível."),
        };
        log.info(
            "recepção",
            format_args!("amigo={peer} · decodificador={decoder_name}"),
        );
        format!(
            "queue name=playback_video_queue max-size-buffers=1024 max-size-bytes=0 max-size-time=350000000 leaky=downstream ! {decode} ! \
             valve name=video_gate drop=true drop-mode=forward-sticky-events ! \
             queue max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
             videoconvertscale ! capsfilter name=video_size ! \
             appsink name=frames sync=false async=false max-buffers=1 drop=true enable-last-sample=false wait-on-eos=false"
        )
    };
    let bin = gst::parse::bin_from_description(&branch, true)
        .context("Falha ao preparar a reprodução.")?;
    if let Some(depay) = bin.by_name("playback_depay") {
        if depay.has_property("request-keyframe") {
            depay.set_property("request-keyframe", true);
        }
        // Do not stall indefinitely on partial keyframes under packet loss;
        // let the decoder recover and display frames while PLI/NACK runs.
        if depay.has_property("wait-for-keyframe") {
            depay.set_property("wait-for-keyframe", false);
        }
        let counters = Arc::downgrade(output);
        let probe_pad = bin
            .by_name("playback_parse")
            .and_then(|parse| parse.static_pad("src"))
            .or_else(|| depay.static_pad("src"));
        if let Some(pad) = probe_pad {
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let (Some(counters), Some(buffer)) = (counters.upgrade(), info.buffer()) {
                    counters.compressed_frames.fetch_add(1, Relaxed);
                    if !buffer
                        .flags()
                        .intersects(gst::BufferFlags::DELTA_UNIT | gst::BufferFlags::HEADER)
                    {
                        counters.keyframes.fetch_add(1, Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }
        *output.video_feedback.lock().unwrap() = depay.static_pad("sink");
    }
    let audio_branch = codec == "OPUS";
    let queue_name = if audio_branch {
        "playback_audio_queue"
    } else {
        "playback_video_queue"
    };
    let queue = bin
        .by_name(queue_name)
        .context("Fila de reprodução indisponível.")?;
    let counters = Arc::downgrade(output);
    queue.connect("overrun", false, move |_| {
        if let Some(counters) = counters.upgrade() {
            let overruns = if audio_branch {
                &counters.audio_overruns
            } else {
                &counters.video_overruns
            };
            overruns.fetch_add(1, Relaxed);
        }
        None
    });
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
    pipeline.add(&bin)?;
    bin.sync_state_with_parent()?;
    pad.link(
        &bin.static_pad("sink")
            .context("Entrada de reprodução indisponível.")?,
    )?;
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
