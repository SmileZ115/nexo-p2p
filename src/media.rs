use std::{
    sync::mpsc,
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
    capture::{self, Capture},
    diagnostics::Diagnostics,
    display::Target,
    metrics::{self, Metrics, Sample},
    signal::{Kind, Signal},
};

const STUN: &str = "stun://stun.l.google.com:19302";
const MAX_PEERS: usize = 8;
const INVITE_LIFETIME: Duration = Duration::from_secs(600);
const ENCODER_TIMEOUT: Duration = Duration::from_secs(4);
const ICE_TIMEOUT: Duration = Duration::from_secs(9);
const AUDIO_KBPS: u32 = 128;

#[derive(Clone, Copy, Serialize)]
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
    #[cfg(windows)]
    H264,
}

impl Codec {
    fn label(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8 · CPU",
            #[cfg(windows)]
            Self::H264 => "H.264 · GPU",
        }
    }

    fn rtp_pipeline(self) -> &'static str {
        match self {
            Self::Vp8 => {
                "rtpvp8pay pt=96 mtu=1200 picture-id-mode=15-bit !                 application/x-rtp,media=video,encoding-name=VP8,clock-rate=90000,payload=96"
            }
            #[cfg(windows)]
            Self::H264 => {
                "rtph264pay pt=96 mtu=1200 config-interval=-1 aggregate-mode=zero-latency !                 application/x-rtp,media=video,encoding-name=H264,clock-rate=90000,payload=96,packetization-mode=(string)1,level-asymmetry-allowed=(string)1"
            }
        }
    }
}

pub struct Broadcast {
    pipeline: gst::Pipeline,
    video: gst::Element,
    audio: gst::Element,
    codec: Codec,
    preset: Preset,
    display: usize,
    lan: bool,
    peers: Vec<Peer>,
    log: Diagnostics,
    metrics: Metrics,
    target: Target,
    _capture: Option<Capture>,
    started: Instant,
}

#[derive(Serialize)]
pub struct BroadcastStatus {
    codec: &'static str,
    display: usize,
    preset: Preset,
    peers: Vec<PeerStatus>,
    source: &'static str,
    metrics: Option<Sample>,
}

#[derive(Serialize)]
struct PeerStatus {
    id: Uuid,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    invite: Option<String>,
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
    last_stats: Instant,
    slow_connection_reported: bool,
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
        }
    }
    Ok(())
}

impl Broadcast {
    pub fn start(
        capture: Capture,
        mut preset: Preset,
        lan: bool,
        log: Diagnostics,
    ) -> Result<Self> {
        let display = &capture.display;
        if display.width > 1 && display.height > 1 {
            let scale = (f64::from(preset.width) / f64::from(display.width))
                .min(f64::from(preset.height) / f64::from(display.height))
                .min(1.0);
            preset.width = ((f64::from(display.width) * scale) as u32 & !1).max(2);
            preset.height = ((f64::from(display.height) * scale) as u32 & !1).max(2);
        }

        let open = |video: &str, audio: &str, codec| {
            Self::open(video, audio, codec, preset, &capture, lan, log.clone())
        };
        let mut broadcast = match display.target {
            Target::Test => {
                let video = format!(
                    "videotestsrc name=capture_video is-live=true pattern=ball ! video/x-raw,format=I420,width={},height={},framerate={}/1 ! {}",
                    preset.width,
                    preset.height,
                    preset.fps,
                    vp8_encoder(preset),
                );
                open(
                    &video,
                    "audiotestsrc name=capture_audio is-live=true freq=440 volume=0.15",
                    Codec::Vp8,
                )?
            }
            #[cfg(windows)]
            Target::Windows { handle } => {
                let audio = format!(
                    "{} name=capture_audio loopback=true low-latency=true",
                    Capture::windows_audio()
                );
                let video = format!(
                    "d3d11screencapturesrc name=capture_video capture-api=dxgi show-cursor=true monitor-handle={handle} ! \
                     video/x-raw(memory:D3D11Memory),framerate={}/1 ! \
                     queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream ! d3d11convert ! \
                     video/x-raw(memory:D3D11Memory),format=NV12,width={},height={},pixel-aspect-ratio=1/1",
                    preset.fps, preset.width, preset.height,
                );
                let gpu = h264_encoder(preset).and_then(|encoder| {
                    match open(&format!("{video} ! {encoder}"), &audio, Codec::H264) {
                        Ok(broadcast) => Some(broadcast),
                        Err(_) => {
                            log.warn("vídeo", "Não foi possível iniciar a codificação H.264 na GPU. Tentando VP8 na CPU.");
                            None
                        }
                    }
                });
                match gpu {
                    Some(broadcast) => broadcast,
                    None => open(
                        &format!(
                            "{video} ! d3d11download ! videoconvert ! {}",
                            vp8_encoder(preset)
                        ),
                        &audio,
                        Codec::Vp8,
                    )
                    .context("Falha ao iniciar a captura da tela ou do áudio do Windows")?,
                }
            }
            #[cfg(target_os = "linux")]
            Target::X11 { .. } | Target::Wayland => {
                let source = capture.linux_video()?;
                let fps = preset.fps;
                let capture_rate = if display.target.uses_picker() {
                    format!("videorate drop-only=true max-rate={fps} ! video/x-raw")
                } else {
                    format!("video/x-raw,framerate={fps}/1")
                };
                let video = format!(
                    "{source} name=capture_video ! {capture_rate} ! \
                     queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
                     videoconvertscale add-borders=true ! video/x-raw,format=I420,width={},height={},pixel-aspect-ratio=1/1 ! {}",
                    preset.width,
                    preset.height,
                    vp8_encoder(preset),
                );
                open(&video, "pulsesrc name=capture_audio device=@DEFAULT_MONITOR@ buffer-time=60000 latency-time=10000", Codec::Vp8)
                    .context("Falha ao iniciar a captura Linux. Confira a saída de som padrão (PulseAudio ou PipeWire-Pulse) e a sessão gráfica.")?
            }
        };
        log.info(
            "captura",
            format_args!(
                "Iniciada · fonte={} · {}×{} a {} fps · {} · áudio Opus estéreo {} kb/s",
                display.target.name(),
                preset.width,
                preset.height,
                preset.fps,
                broadcast.codec.label(),
                AUDIO_KBPS
            ),
        );
        broadcast._capture = Some(capture);
        Ok(broadcast)
    }

    fn open(
        video: &str,
        audio: &str,
        codec: Codec,
        preset: Preset,
        capture: &Capture,
        lan: bool,
        log: Diagnostics,
    ) -> Result<Self> {
        let description = format!(
            "{video} ! tee name=video allow-not-linked=true ! \
             queue max-size-buffers=2 leaky=downstream ! fakesink sync=false async=false \
             {audio} ! audioconvert ! audioresample ! \
             capsfilter name=audio_pcm caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 ! \
             opusenc audio-type=generic bitrate={} inband-fec=true packet-loss-percentage=5 ! \
             tee name=audio allow-not-linked=true ! \
             queue max-size-buffers=4 leaky=downstream ! fakesink sync=false async=false",
            AUDIO_KBPS * 1000,
        );
        let pipeline = gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow!("Falha ao montar a captura."))?;
        #[cfg(target_os = "linux")]
        if capture.display.target.uses_picker() {
            let pad = pipeline
                .by_name("capture_video")
                .and_then(|source| source.static_pad("src"))
                .context("Fonte PipeWire indisponível.")?;
            let nominal = gst::ClockTime::from_nseconds(1_000_000_000 / u64::from(preset.fps));
            // Portal frames can have undefined duration. GStreamer 1.22's
            // drop-only videorate requires a duration when the rate is variable.
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(buffer) = info.buffer_mut() {
                    if buffer.duration().is_none() {
                        buffer.make_mut().set_duration(nominal);
                    }
                }
                gst::PadProbeReturn::Ok
            })
            .context("Falha ao preparar a temporização do PipeWire.")?;
        }
        let video = pipeline.by_name("video").context("Vídeo indisponível.")?;
        let metrics = Metrics::attach(&pipeline, &video)?;
        let mut broadcast = Self {
            video,
            audio: pipeline.by_name("audio").context("Áudio indisponível.")?,
            pipeline,
            codec,
            preset,
            display: capture.display.id,
            lan,
            peers: Vec::new(),
            log,
            metrics,
            target: capture.display.target,
            _capture: None,
            started: Instant::now(),
        };
        broadcast
            .pipeline
            .set_state(gst::State::Playing)
            .map_err(|error| {
                anyhow!(broadcast.media_error().unwrap_or_else(|| error.to_string()))
            })?;
        let deadline = Instant::now() + ENCODER_TIMEOUT;
        while Instant::now() < deadline {
            if let Some(error) = broadcast.media_error() {
                bail!("{error}");
            }
            let ready = |tee: &gst::Element| {
                tee.static_pad("sink")
                    .and_then(|pad| pad.current_caps())
                    .is_some()
            };
            if ready(&broadcast.video) && ready(&broadcast.audio) {
                return Ok(broadcast);
            }
            thread::sleep(Duration::from_millis(20));
        }
        bail!(
            "A captura não produziu vídeo e áudio a tempo. Confirme se a tela está ativa e se existe uma saída de som padrão."
        );
    }

    pub fn media_error(&mut self) -> Option<String> {
        for message in self.pipeline.bus()?.iter() {
            use gst::MessageView;
            match message.view() {
                MessageView::Error(error) => {
                    let gst_error = error.error();
                    let label = match error.src().map(|src| src.name()).as_deref() {
                        Some("capture_video") => "fonte de vídeo",
                        Some("capture_audio") => "fonte de áudio",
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
                    self.log.warn(
                        "gstreamer",
                        format_args!(
                            "{label}: domínio={domain:?} recurso={:?} fluxo={:?}",
                            gst_error.kind::<gst::ResourceError>(),
                            gst_error.kind::<gst::StreamError>()
                        ),
                    );
                    return Some(format!("{label}: {gst_error}"));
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

    pub fn monitor(&mut self) {
        self.metrics.poll(self.preset.fps, &self.log);
        self.expire_invites();
        for peer in &mut self.peers {
            peer.monitor(&self.log);
        }
    }

    pub fn status(&self) -> BroadcastStatus {
        BroadcastStatus {
            codec: self.codec.label(),
            display: self.display,
            preset: self.preset,
            peers: self.peers.iter().map(Peer::status).collect(),
            source: self.target.name(),
            metrics: self.metrics.latest,
        }
    }

    pub fn invite(&mut self) -> Result<(Uuid, String)> {
        self.expire_invites();
        ensure!(
            self.peers.len() < MAX_PEERS,
            "A transmissão aceita até {MAX_PEERS} conexões."
        );
        let mut peer = Peer::add(self)?;
        let code = peer.create_offer(self.lan, &self.log)?;
        peer.offer = Some(code.clone());
        let id = peer.id;
        self.peers.push(peer);
        Ok((id, code))
    }

    pub fn answer(&mut self, answer: Signal) -> Result<()> {
        self.expire_invites();
        let peer = self
            .peers
            .iter_mut()
            .find(|peer| peer.id == answer.id)
            .context("A resposta é de outro convite ou o convite expirou.")?;
        peer.apply_answer(answer.sdp, self.lan, &self.log)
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
    }

    fn expire_invites(&mut self) {
        self.peers.retain(|peer| {
            let active = peer.answer.is_some() || peer.created.elapsed() < INVITE_LIFETIME;
            if !active {
                self.log.info(
                    "webrtc",
                    format_args!("amigo={} convite expirado", peer.label()),
                );
            }
            active
        });
    }
}

impl Drop for Broadcast {
    fn drop(&mut self) {
        self.peers.clear();
        let _ = self.pipeline.set_state(gst::State::Null);
        if self._capture.is_some() {
            self.log.info(
                "captura",
                format_args!("Encerrada após {} s", self.started.elapsed().as_secs()),
            );
        }
    }
}

impl Peer {
    fn add(broadcast: &Broadcast) -> Result<Self> {
        let stun = if broadcast.lan {
            String::new()
        } else {
            format!(" stun-server={STUN}")
        };
        let queue =
            "queue max-size-time=180000000 max-size-bytes=0 max-size-buffers=0 leaky=downstream";
        let description = format!(
            "webrtcbin name=rtc bundle-policy=max-bundle latency=80{stun}              {queue} name=video_in ! {} ! rtc.              {queue} name=audio_in ! rtpopuspay pt=111 mtu=1200 !              application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,payload=111 ! rtc.",
            broadcast.codec.rtp_pipeline(),
        );
        let bin = gst::parse::bin_from_description(&description, false)?;
        let rtc = bin.by_name("rtc").context("WebRTC indisponível.")?;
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
            last_stats: Instant::now(),
            slow_connection_reported: false,
        };
        for pad in peer.rtc.sink_pads() {
            let transceiver = pad.property::<WebRTCRTPTransceiver>("transceiver");
            transceiver.set_direction(WebRTCRTPTransceiverDirection::Sendonly);
        }
        broadcast.pipeline.add(&peer.bin)?;
        for name in ["video_in", "audio_in"] {
            let queue = peer
                .bin
                .by_name(name)
                .context("Fila WebRTC indisponível.")?;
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
        for (name, tee) in [
            ("video_in", &broadcast.video),
            ("audio_in", &broadcast.audio),
        ] {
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

    fn create_offer(&self, lan: bool, log: &Diagnostics) -> Result<String> {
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

        let deadline = Instant::now()
            + if lan {
                Duration::from_secs(3)
            } else {
                ICE_TIMEOUT
            };
        while self
            .rtc
            .property::<WebRTCICEGatheringState>("ice-gathering-state")
            != WebRTCICEGatheringState::Complete
            && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(30));
        }
        let description = self
            .rtc
            .property::<Option<WebRTCSessionDescription>>("local-description")
            .context("O convite não tem uma descrição de conexão.")?;
        let sdp = description.sdp().as_text()?;
        ensure!(
            sdp.lines().any(|line| line.starts_with("a=candidate:")),
            "Nenhum endereço de rede disponível para gerar o convite."
        );
        metrics::report_candidates("convite", &self.label(), &sdp, lan, log);
        Signal {
            id: self.id,
            kind: Kind::Offer,
            sdp,
            lan,
        }
        .encode()
    }

    fn apply_answer(&mut self, sdp: String, lan: bool, log: &Diagnostics) -> Result<()> {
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
        self.offer = None;
        Ok(())
    }

    fn label(&self) -> String {
        self.id.simple().to_string()[..8].to_owned()
    }

    fn monitor(&mut self, log: &Diagnostics) {
        let state = self.connection_state();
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
                    "amigo={} falha na conexão direta. Compare os candidatos ICE e verifique NAT ou firewall se a negociação não avançou.",
                    self.label()
                ));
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
        if state == "connected" && self.last_stats.elapsed() >= Duration::from_secs(6) {
            metrics::poll_network(&self.rtc, self.label(), log.clone());
            self.last_stats = Instant::now();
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

fn rtc_request(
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

fn vp8_encoder(preset: Preset) -> String {
    let threads = thread::available_parallelism().map_or(2, |count| count.get().clamp(1, 4));
    format!(
        "vp8enc deadline=1 cpu-used=8 threads={threads} target-bitrate={} end-usage=cbr          lag-in-frames=0 keyframe-max-dist={} error-resilient=default",
        preset.kbps * 1000,
        preset.fps,
    )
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
        "mfh264enc {settings} ! h264parse config-interval=-1 !          video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au"
    ))
}
