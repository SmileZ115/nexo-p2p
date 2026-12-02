use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use janjinha_core::{
    codec::VideoFormat,
    delivery::FrameDelivery,
    route::{Route, RouteLog, RouteReport},
};
use iroh::{
    Endpoint, EndpointAddr, RelayMode,
    endpoint::{Connection, PathId, PortmapperConfig, QuicTransportConfig, VarInt, presets},
};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Handle,
    sync::{mpsc, watch},
    time::timeout,
};
use uuid::Uuid;

use crate::{diagnostics::Diagnostics, metrics, room::hybrid_dns_resolver};

pub const ALPN: &[u8] = b"janjinha/moq/1";
pub const AUDIO_PRIORITY: i32 = 100;
pub const VIDEO_PRIORITY: i32 = 10;
pub const BUFFER_KEYFRAME_THRESHOLD_MS: u32 = 450;

const TRACK_AUDIO: u8 = 1;
/// Video for a viewer that did not say what it decodes (0.22.12 and
/// older): H.264 or VP8, as its offer says.
const TRACK_VIDEO: u8 = 2;
/// Video whose stream header names its format after the group id, for
/// viewers that said what they decode. Older viewers ignore track ids they
/// do not know.
const TRACK_VIDEO_TAGGED: u8 = 3;
const FLAG_KEYFRAME: u8 = 1 << 0;
const MAX_CONTROL_BYTES: usize = 64 * 1024;
const MAX_OBJECT_BYTES: usize = 8 * 1024 * 1024;
const GOP_WRITE_TIMEOUT: Duration = Duration::from_millis(2500);
/// How long a video sender waits for stream credit before dropping the GOP.
const GOP_OPEN_TIMEOUT: Duration = GOP_WRITE_TIMEOUT;
/// How long an audio object may take to write, or its group to get stream
/// credit, before the 100 ms group is dropped.
const AUDIO_WRITE_TIMEOUT: Duration = Duration::from_millis(250);
const AUDIO_GROUP_FRAMES: usize = 5;
/// Uni streams a peer may keep open towards this endpoint. Audio opens one per
/// 100 ms group and video one per GOP, and a stream's credit only returns once
/// it is fully delivered. On a relayed path that takes 10+ s to drain (12-14 s
/// RTTs in user logs), QUIC's default of 100 ran out after ~9 s and every
/// sender blocked in `open_uni` (0 fps). Bytes in flight stay bounded by the
/// send window; this only stops the stream count from being the first limit.
const MAX_CONCURRENT_UNI_STREAMS: u32 = 512;

static RUNTIME: OnceLock<Handle> = OnceLock::new();

pub fn init_runtime(handle: Handle) {
    let _ = RUNTIME.set(handle);
}

fn runtime() -> Result<Handle> {
    if let Ok(handle) = Handle::try_current() {
        return Ok(handle);
    }
    RUNTIME
        .get()
        .cloned()
        .context("Runtime assíncrono não inicializado.")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoqOffer {
    pub addr: EndpointAddr,
    pub stream_id: Uuid,
    pub token: Uuid,
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub has_audio: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MoqAnswer {
    pub viewer_id: Uuid,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMsg {
    Subscribe {
        stream_id: Uuid,
        token: Uuid,
        nick: String,
        /// Video formats the viewer decodes (`VideoFormat::name`). Absent
        /// from 0.22.12 and older viewers, which decode only H.264 and VP8
        /// and read only `TRACK_VIDEO`; older publishers ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decoders: Option<Vec<String>>,
    },
    SubscribeOk {
        codec: String,
        width: u32,
        height: u32,
        fps: u32,
        has_audio: bool,
    },
    SubscribeError {
        message: String,
    },
    TrackMeta {
        codec: String,
        width: u32,
        height: u32,
        fps: u32,
        has_audio: bool,
    },
    Telemetry {
        decoded_fps: u32,
        buffer_ms: u32,
        acked_bytes: u64,
        acked_frames: u64,
        dropped_groups: u64,
        request_keyframe: bool,
        /// Presentation time of the newest video frame received. Lets the
        /// publisher count frames that never arrived (the tail of GOPs cut
        /// by a slow path). Absent from 0.22.11 and older viewers; older
        /// publishers ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        newest_pts_ms: Option<u64>,
    },
    RequestKeyframe,
}

#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub track: u8,
    /// Format of a video frame; `None` for audio.
    pub format: Option<VideoFormat>,
    pub group_id: u64,
    pub object_id: u32,
    pub pts_ms: u64,
    pub keyframe: bool,
    pub payload: Arc<[u8]>,
}

#[derive(Clone, Debug, Default)]
pub struct PeerTelemetry {
    pub sampled_at: Option<Instant>,
    pub acked_bytes: u64,
    pub acked_frames: u64,
    pub dropped_groups: u64,
    pub decoded_fps: u32,
    pub buffer_ms: u32,
    pub rtt_ms: Option<f64>,
    pub kbps: Option<u32>,
    pub loss_frac: Option<f64>,
    pub lost_groups_local: u64,
    pub sent_groups_local: u64,
    pub last_local_drop_at: Option<Instant>,
    /// Share of video frames sent since the previous report that never
    /// reached the viewer; `None` until a viewer that reports it does.
    pub frame_loss: Option<f64>,
    /// Video frames handed to this viewer against the frames it received.
    delivery: FrameDelivery,
    prev_acked_bytes: u64,
    prev_dropped_groups: u64,
    prev_lost_groups_local: u64,
    prev_sent_groups: u64,
}

impl PeerTelemetry {
    pub fn record_local_drop(&mut self) {
        self.lost_groups_local += 1;
        self.last_local_drop_at = Some(Instant::now());
    }

    pub fn is_locally_congested(&self) -> bool {
        self.last_local_drop_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
    }

    /// A video frame was handed to this viewer's sender.
    pub fn offered_video(&mut self, pts_ms: u64) {
        self.delivery.offered(pts_ms);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_telemetry(
        &mut self,
        now: Instant,
        decoded_fps: u32,
        buffer_ms: u32,
        acked_bytes: u64,
        acked_frames: u64,
        dropped_groups: u64,
        rtt_ms: Option<f64>,
        newest_pts_ms: Option<u64>,
    ) {
        // Viewers report the newest frame only once they have one.
        let frame_loss =
            newest_pts_ms.and_then(|pts_ms| self.delivery.report(pts_ms, acked_frames));
        if frame_loss.is_some() {
            self.frame_loss = frame_loss;
        }
        if let Some(prev) = self.sampled_at {
            let dt = now.duration_since(prev).as_secs_f64().max(0.1);
            let delta_bytes = acked_bytes.saturating_sub(self.prev_acked_bytes);
            self.kbps = Some(((delta_bytes as f64 * 8.0 / dt) / 1000.0).round() as u32);
            let delta_remote_drop = dropped_groups.saturating_sub(self.prev_dropped_groups);
            let delta_local_drop = self
                .lost_groups_local
                .saturating_sub(self.prev_lost_groups_local);
            let delta_drop = delta_remote_drop.max(delta_local_drop);
            let delta_sent = self.sent_groups_local.saturating_sub(self.prev_sent_groups);
            let total = delta_sent + delta_drop;
            let group_loss = if total > 0 {
                (delta_drop as f64 / total as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            self.loss_frac = Some(group_loss.max(frame_loss.unwrap_or(0.0)));
        }
        self.prev_acked_bytes = acked_bytes;
        self.prev_dropped_groups = dropped_groups;
        self.prev_lost_groups_local = self.lost_groups_local;
        self.prev_sent_groups = self.sent_groups_local;
        self.sampled_at = Some(now);
        self.decoded_fps = decoded_fps;
        self.buffer_ms = buffer_ms;
        self.acked_bytes = acked_bytes;
        self.acked_frames = acked_frames;
        self.dropped_groups = dropped_groups;
        self.rtt_ms = rtt_ms;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ConnState {
    Connecting = 0,
    Connected = 1,
    Disconnected = 2,
    Failed = 3,
}

impl ConnState {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Connected,
            2 => Self::Disconnected,
            3 => Self::Failed,
            _ => Self::Connecting,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Disconnected => "disconnected",
            Self::Failed => "failed",
        }
    }
}

fn selected_path_rtt_ms(conn: &Connection) -> Option<f64> {
    let paths = conn.paths();
    paths
        .iter()
        .find(|p| p.is_selected())
        .or_else(|| paths.iter().next())
        .map(|p| p.rtt().as_secs_f64() * 1000.0)
        .or_else(|| conn.rtt(PathId::ZERO).map(|d| d.as_secs_f64() * 1000.0))
}

fn selected_route(conn: &Connection) -> Route {
    let paths = conn.paths();
    let Some(path) = paths.iter().find(|p| p.is_selected()).or_else(|| paths.iter().next()) else {
        return Route::Unknown;
    };
    if path.is_ip() {
        Route::Direct
    } else if path.is_relay() {
        Route::Relay
    } else {
        Route::Unknown
    }
}

fn route_label(route: Route) -> &'static str {
    match route {
        Route::Direct => "direto",
        Route::Relay => "relay",
        Route::Unknown => "indefinido",
    }
}

/// Log text for a route report, followed by the connection's current RTT.
fn describe_route(report: RouteReport, rtt_ms: Option<f64>) -> String {
    let route = match report {
        RouteReport::Switched { from, to } => {
            format!("rota mudou: {} → {}", route_label(from), route_label(to))
        }
        RouteReport::Still(route) => format!("rota={}", route_label(route)),
    };
    match rtt_ms {
        Some(rtt) => format!("{route} · rtt={rtt:.0} ms"),
        None => route,
    }
}

fn percent(fraction: Option<f64>) -> String {
    fraction.map_or_else(|| "—".to_owned(), |f| format!("{:.0}%", f * 100.0))
}

pub async fn bind_endpoint(lan: bool, accept_alpn: bool) -> Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_concurrent_uni_streams(VarInt::from_u32(MAX_CONCURRENT_UNI_STREAMS))
        .send_window(if lan { 4 * 1024 * 1024 } else { 1_500_000 })
        .receive_window(VarInt::from_u32(if lan { 4 * 1024 * 1024 } else { 2 * 1024 * 1024 }))
        .stream_receive_window(VarInt::from_u32(if lan { 2 * 1024 * 1024 } else { 1024 * 1024 }))
        .build();
    let mut builder = Endpoint::builder(presets::Minimal)
        .transport_config(transport)
        .relay_mode(if lan {
            RelayMode::Disabled
        } else {
            RelayMode::Default
        });
    if lan {
        // A LAN-only session has no use for a router port open to the Internet.
        builder = builder.portmapper_config(PortmapperConfig::Disabled);
    } else {
        builder = builder.dns_resolver(hybrid_dns_resolver()).proxy_from_env();
    }
    if accept_alpn {
        builder = builder.alpns(vec![ALPN.to_vec()]);
    }
    let endpoint = builder.bind().await?;
    if !lan {
        let _ = timeout(Duration::from_secs(4), endpoint.online()).await;
    }
    Ok(endpoint)
}

async fn write_control(send: &mut iroh::endpoint::SendStream, msg: &ControlMsg) -> Result<()> {
    let bytes = serde_json::to_vec(msg)?;
    ensure!(bytes.len() <= MAX_CONTROL_BYTES, "Mensagem de controle grande demais.");
    let len = (bytes.len() as u32).to_be_bytes();
    send.write_all(&len).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

async fn read_control(recv: &mut iroh::endpoint::RecvStream) -> Result<ControlMsg> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    ensure!(len <= MAX_CONTROL_BYTES, "Mensagem de controle excedeu o limite.");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(serde_json::from_slice(&buf)?)
}

async fn write_uni_header(
    send: &mut iroh::endpoint::SendStream,
    track: u8,
    group_id: u64,
) -> Result<()> {
    let mut header = [0u8; 9];
    header[0] = track;
    header[1..9].copy_from_slice(&group_id.to_be_bytes());
    send.write_all(&header).await?;
    Ok(())
}

/// The byte that names `format` in a `TRACK_VIDEO_TAGGED` header.
fn format_id(format: VideoFormat) -> u8 {
    match format {
        VideoFormat::Vp8 => 1,
        VideoFormat::H264 => 2,
        VideoFormat::H265 => 3,
        VideoFormat::Av1 => 4,
    }
}

fn format_from_id(id: u8) -> Option<VideoFormat> {
    VideoFormat::ALL
        .into_iter()
        .find(|&format| format_id(format) == id)
}

/// Opens a video group for a viewer: on the legacy track for one that did
/// not say what it decodes, else on the tagged track with its format.
async fn write_video_header(
    send: &mut iroh::endpoint::SendStream,
    tagged: bool,
    format: VideoFormat,
    group_id: u64,
) -> Result<()> {
    if !tagged {
        return write_uni_header(send, TRACK_VIDEO, group_id).await;
    }
    write_uni_header(send, TRACK_VIDEO_TAGGED, group_id).await?;
    send.write_all(&[format_id(format)]).await?;
    Ok(())
}

async fn read_uni_header(recv: &mut iroh::endpoint::RecvStream) -> Result<(u8, u64)> {
    let mut header = [0u8; 9];
    recv.read_exact(&mut header).await?;
    let track = header[0];
    let group_id = u64::from_be_bytes(header[1..9].try_into().unwrap());
    Ok((track, group_id))
}

async fn write_object(
    send: &mut iroh::endpoint::SendStream,
    object_id: u32,
    pts_ms: u64,
    keyframe: bool,
    payload: &[u8],
) -> Result<()> {
    ensure!(payload.len() <= MAX_OBJECT_BYTES, "Objeto MoQ grande demais.");
    let mut hdr = [0u8; 17];
    hdr[0..4].copy_from_slice(&object_id.to_be_bytes());
    hdr[4..12].copy_from_slice(&pts_ms.to_be_bytes());
    hdr[12] = if keyframe { FLAG_KEYFRAME } else { 0 };
    hdr[13..17].copy_from_slice(&(payload.len() as u32).to_be_bytes());
    send.write_all(&hdr).await?;
    send.write_all(payload).await?;
    Ok(())
}

async fn read_object(
    recv: &mut iroh::endpoint::RecvStream,
) -> Result<Option<(u32, u64, bool, Vec<u8>)>> {
    let mut hdr = [0u8; 17];
    match recv.read_exact(&mut hdr).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let object_id = u32::from_be_bytes(hdr[0..4].try_into().unwrap());
    let pts_ms = u64::from_be_bytes(hdr[4..12].try_into().unwrap());
    let keyframe = (hdr[12] & FLAG_KEYFRAME) != 0;
    let len = u32::from_be_bytes(hdr[13..17].try_into().unwrap()) as usize;
    ensure!(len <= MAX_OBJECT_BYTES, "Objeto MoQ excedeu o limite.");
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some((object_id, pts_ms, keyframe, buf)))
}

pub struct PeerInvite {
    pub id: Uuid,
    pub token: Uuid,
    pub created: Instant,
    pub nick: Mutex<Option<String>>,
    pub state: AtomicU8,
    pub ended_at: Mutex<Option<Instant>>,
    pub telemetry: Mutex<PeerTelemetry>,
    pub video_tx: Mutex<Option<mpsc::Sender<MediaFrame>>>,
    pub audio_tx: Mutex<Option<mpsc::Sender<MediaFrame>>>,
    /// Video formats the viewer said it decodes; `None` until it subscribes,
    /// and for a viewer that does not say (0.22.12 and older).
    pub decoders: Mutex<Option<Vec<VideoFormat>>>,
    /// The format the invite named. A viewer that does not say what it
    /// decodes built its one decoder for this format.
    pub offered: Option<VideoFormat>,
    pub stop: watch::Sender<bool>,
}

impl PeerInvite {
    /// Whether this viewer can decode video in `format`.
    pub fn decodes(&self, format: VideoFormat) -> bool {
        match self.decoders.lock().unwrap().as_deref() {
            Some(decoders) => decoders.contains(&format),
            None => self.offered == Some(format),
        }
    }

    /// Every video format this viewer can decode.
    pub fn decodable(&self) -> Vec<VideoFormat> {
        self.decoders
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| self.offered.into_iter().collect())
    }

    /// Whether this viewer reads `TRACK_VIDEO_TAGGED`.
    fn reads_tagged_video(&self) -> bool {
        self.decoders.lock().unwrap().is_some()
    }

    pub fn label(&self) -> String {
        let short = &self.id.simple().to_string()[..8];
        self.nick
            .lock()
            .ok()
            .and_then(|n| n.clone())
            .map_or_else(|| short.to_owned(), |nick| format!("{nick} ({short})"))
    }

    pub fn conn_state(&self) -> ConnState {
        ConnState::from_u8(self.state.load(Relaxed))
    }
}

pub struct Publisher {
    pub stream_id: Uuid,
    endpoint: Endpoint,
    pub addr: EndpointAddr,
    codec: Mutex<String>,
    width: AtomicU32,
    height: AtomicU32,
    fps: AtomicU32,
    has_audio: AtomicBool,
    peers: Arc<Mutex<Vec<Arc<PeerInvite>>>>,
    keyframe_trigger: Arc<dyn Fn() + Send + Sync>,
    video_group_id: AtomicU64,
    video_object_id: AtomicU32,
    audio_group_id: AtomicU64,
    audio_object_id: AtomicU32,
    shutdown: watch::Sender<bool>,
}

impl Publisher {
    pub fn start(
        stream_id: Uuid,
        lan: bool,
        codec: String,
        width: u32,
        height: u32,
        fps: u32,
        has_audio: bool,
        log: Diagnostics,
        keyframe_trigger: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>> {
        let handle = runtime()?;
        let endpoint = handle.block_on(bind_endpoint(lan, true))?;
        let addr = endpoint.addr();
        let (shutdown, mut shutdown_rx) = watch::channel(false);
        let peers: Arc<Mutex<Vec<Arc<PeerInvite>>>> = Arc::new(Mutex::new(Vec::new()));

        let publisher = Arc::new(Self {
            stream_id,
            endpoint: endpoint.clone(),
            addr,
            codec: Mutex::new(codec),
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            fps: AtomicU32::new(fps),
            has_audio: AtomicBool::new(has_audio),
            peers: peers.clone(),
            keyframe_trigger,
            video_group_id: AtomicU64::new(0),
            video_object_id: AtomicU32::new(0),
            audio_group_id: AtomicU64::new(0),
            audio_object_id: AtomicU32::new(0),
            shutdown,
        });

        let weak = Arc::downgrade(&publisher);
        handle.spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    incoming = endpoint.accept() => {
                        let Some(incoming) = incoming else { break };
                        let Some(pub_ref) = weak.upgrade() else { break };
                        let log = log.clone();
                        tokio::spawn(async move {
                            if let Err(err) = pub_ref.handle_incoming(incoming, log.clone()).await {
                                log.warn("moq", format_args!("Conexão MoQ encerrada · {err:#}"));
                            }
                        });
                    }
                }
            }
            endpoint.close().await;
        });

        Ok(publisher)
    }

    /// Names `codec` in the invites made from now on.
    pub fn set_codec(&self, codec: &str) {
        *self.codec.lock().unwrap() = codec.to_owned();
    }

    pub fn update_meta(&self, width: u32, height: u32, fps: u32) {
        self.width.store(width, Relaxed);
        self.height.store(height, Relaxed);
        self.fps.store(fps, Relaxed);
    }

    pub fn create_invite(&self, max_peers: usize) -> Result<MoqOffer> {
        let mut peers = self.peers.lock().unwrap();
        peers.retain(|p| {
            let s = p.conn_state();
            if s == ConnState::Failed || s == ConnState::Disconnected {
                p.ended_at
                    .lock()
                    .ok()
                    .and_then(|t| *t)
                    .is_none_or(|t| t.elapsed() < Duration::from_secs(2))
            } else if s == ConnState::Connecting {
                p.created.elapsed() < Duration::from_secs(20)
            } else {
                true
            }
        });
        if peers.len() >= max_peers {
            peers.retain(|p| {
                !matches!(
                    p.conn_state(),
                    ConnState::Failed | ConnState::Disconnected | ConnState::Connecting
                )
            });
        }
        ensure!(
            peers.len() < max_peers,
            "A transmissão aceita até {max_peers} conexões."
        );
        let (stop, _) = watch::channel(false);
        let codec = self.codec.lock().unwrap().clone();
        let peer = Arc::new(PeerInvite {
            id: Uuid::new_v4(),
            token: Uuid::new_v4(),
            created: Instant::now(),
            nick: Mutex::new(None),
            state: AtomicU8::new(ConnState::Connecting as u8),
            ended_at: Mutex::new(None),
            telemetry: Mutex::new(PeerTelemetry::default()),
            video_tx: Mutex::new(None),
            audio_tx: Mutex::new(None),
            decoders: Mutex::new(None),
            offered: VideoFormat::from_name(&codec),
            stop,
        });
        let token = peer.token;
        peers.push(peer);
        Ok(MoqOffer {
            addr: self.endpoint.addr(),
            stream_id: self.stream_id,
            token,
            codec,
            width: self.width.load(Relaxed),
            height: self.height.load(Relaxed),
            fps: self.fps.load(Relaxed),
            has_audio: self.has_audio.load(Relaxed),
        })
    }

    pub fn remove_peer(&self, id: Uuid) {
        let mut peers = self.peers.lock().unwrap();
        peers.retain(|p| {
            if p.id == id {
                let _ = p.stop.send(true);
                false
            } else {
                true
            }
        });
    }

    pub fn peers_snapshot(&self) -> Vec<Arc<PeerInvite>> {
        self.peers.lock().unwrap().clone()
    }

    /// Sends a video frame to every connected viewer that decodes `format`.
    /// The first frame of a format must be a keyframe.
    pub fn push_video(&self, format: VideoFormat, pts_ms: u64, keyframe: bool, payload: Vec<u8>) {
        let (group_id, object_id) = if keyframe || self.video_group_id.load(Relaxed) == 0 {
            let g = self.video_group_id.fetch_add(1, Relaxed) + 1;
            self.video_object_id.store(1, Relaxed);
            (g, 0)
        } else {
            let g = self.video_group_id.load(Relaxed);
            let o = self.video_object_id.fetch_add(1, Relaxed);
            (g, o)
        };
        let frame = MediaFrame {
            track: TRACK_VIDEO,
            format: Some(format),
            group_id,
            object_id,
            pts_ms,
            keyframe,
            payload: Arc::from(payload),
        };
        let peers = self.peers.lock().unwrap();
        for peer in peers.iter() {
            if peer.conn_state() != ConnState::Connected || !peer.decodes(format) {
                continue;
            }
            if let Some(tx) = peer.video_tx.lock().unwrap().as_ref() {
                let queued = tx.try_send(frame.clone()).is_ok();
                if let Ok(mut t) = peer.telemetry.lock() {
                    t.offered_video(pts_ms);
                    if !queued {
                        t.record_local_drop();
                    }
                }
            }
        }
    }

    pub fn push_audio(&self, pts_ms: u64, payload: Vec<u8>) {
        let prev_obj = self.audio_object_id.fetch_add(1, Relaxed);
        let (group_id, object_id) = if prev_obj == 0 || prev_obj as usize >= AUDIO_GROUP_FRAMES {
            let g = self.audio_group_id.fetch_add(1, Relaxed) + 1;
            self.audio_object_id.store(1, Relaxed);
            (g, 0)
        } else {
            (self.audio_group_id.load(Relaxed), prev_obj)
        };
        let frame = MediaFrame {
            track: TRACK_AUDIO,
            format: None,
            group_id,
            object_id,
            pts_ms,
            keyframe: object_id == 0,
            payload: Arc::from(payload),
        };
        let peers = self.peers.lock().unwrap();
        for peer in peers.iter() {
            if peer.conn_state() != ConnState::Connected {
                continue;
            }
            if let Some(tx) = peer.audio_tx.lock().unwrap().as_ref() {
                let _ = tx.try_send(frame.clone());
            }
        }
    }

    async fn handle_incoming(
        self: Arc<Self>,
        incoming: iroh::endpoint::Incoming,
        log: Diagnostics,
    ) -> Result<()> {
        let conn = incoming.await?;
        let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await?;
        ctrl_send.set_priority(i32::MAX)?;
        let ControlMsg::Subscribe {
            stream_id,
            token,
            nick,
            decoders,
        } = timeout(Duration::from_secs(10), read_control(&mut ctrl_recv)).await??
        else {
            bail!("Mensagem inicial inválida.");
        };

        let peer = {
            let peers = self.peers.lock().unwrap();
            peers
                .iter()
                .find(|p| p.token == token && stream_id == self.stream_id)
                .cloned()
        };
        let Some(peer) = peer else {
            let _ = write_control(
                &mut ctrl_send,
                &ControlMsg::SubscribeError {
                    message: "Convite MoQ inválido ou expirado.".into(),
                },
            )
            .await;
            bail!("Token inválido de inscrição MoQ.");
        };

        *peer.nick.lock().unwrap() = Some(nick.clone());
        *peer.decoders.lock().unwrap() = decoders.map(|names| {
            names
                .iter()
                .filter_map(|name| VideoFormat::from_name(name))
                .collect()
        });
        {
            let mut peers = self.peers.lock().unwrap();
            peers.retain(|p| {
                if p.id != peer.id
                    && matches!(p.conn_state(), ConnState::Failed | ConnState::Disconnected)
                    && p.nick
                        .lock()
                        .ok()
                        .and_then(|n| n.clone())
                        .as_deref()
                        == Some(nick.as_str())
                {
                    false
                } else {
                    true
                }
            });
        }
        let ok = ControlMsg::SubscribeOk {
            codec: self.codec.lock().unwrap().clone(),
            width: self.width.load(Relaxed),
            height: self.height.load(Relaxed),
            fps: self.fps.load(Relaxed),
            has_audio: self.has_audio.load(Relaxed),
        };
        write_control(&mut ctrl_send, &ok).await?;

        let (vtx, vrx) = mpsc::channel::<MediaFrame>(120);
        let (atx, arx) = mpsc::channel::<MediaFrame>(64);
        *peer.video_tx.lock().unwrap() = Some(vtx);
        *peer.audio_tx.lock().unwrap() = Some(atx);
        peer.state.store(ConnState::Connected as u8, Relaxed);
        let connected_route = selected_route(&conn);
        log.info(
            "moq",
            format_args!(
                "amigo={} conectado via QUIC/MoQ · rota={}",
                peer.label(),
                route_label(connected_route),
            ),
        );
        let mut route_log = RouteLog::new(Instant::now(), connected_route);
        (self.keyframe_trigger)();

        let mut stop_rx = peer.stop.subscribe();
        let conn_v = conn.clone();
        let peer_v = peer.clone();
        let kf_trigger = self.keyframe_trigger.clone();
        let mut stop_v = peer.stop.subscribe();
        let video_task = tokio::spawn(async move {
            Self::run_video_sender(conn_v, vrx, peer_v, kf_trigger, &mut stop_v).await;
        });

        let conn_a = conn.clone();
        let mut stop_a = peer.stop.subscribe();
        let audio_task = tokio::spawn(async move {
            Self::run_audio_sender(conn_a, arx, &mut stop_a).await;
        });

        let kf_ctrl = self.keyframe_trigger.clone();
        let mut last_kf_ctrl = Instant::now() - Duration::from_secs(1);
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                msg = read_control(&mut ctrl_recv) => {
                    match msg {
                        Ok(ControlMsg::RequestKeyframe) => {
                            if last_kf_ctrl.elapsed() >= Duration::from_millis(300) {
                                last_kf_ctrl = Instant::now();
                                (kf_ctrl)();
                            }
                        }
                        Ok(ControlMsg::Telemetry {
                            decoded_fps,
                            buffer_ms,
                            acked_bytes,
                            acked_frames,
                            dropped_groups,
                            request_keyframe,
                            newest_pts_ms,
                        }) => {
                            if (request_keyframe || buffer_ms > BUFFER_KEYFRAME_THRESHOLD_MS)
                                && last_kf_ctrl.elapsed() >= Duration::from_millis(300)
                            {
                                last_kf_ctrl = Instant::now();
                                (kf_ctrl)();
                            }
                            let rtt_ms = selected_path_rtt_ms(&conn);
                            let mut frame_loss = None;
                            if let Ok(mut t) = peer.telemetry.lock() {
                                t.record_telemetry(
                                    Instant::now(),
                                    decoded_fps,
                                    buffer_ms,
                                    acked_bytes,
                                    acked_frames,
                                    dropped_groups,
                                    rtt_ms,
                                    newest_pts_ms,
                                );
                                frame_loss = t.frame_loss;
                            }
                            if let Some(report) = route_log.observe(Instant::now(), selected_route(&conn)) {
                                log.info(
                                    "moq",
                                    format_args!(
                                        "amigo={} · {} · perda de quadros={} · fps decodificado={decoded_fps}",
                                        peer.label(),
                                        describe_route(report, rtt_ms),
                                        percent(frame_loss),
                                    ),
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }

        let _ = peer.stop.send(true);
        video_task.abort();
        audio_task.abort();
        peer.state.store(ConnState::Disconnected as u8, Relaxed);
        *peer.ended_at.lock().unwrap() = Some(Instant::now());
        conn.close(0u32.into(), b"done");
        log.info("moq", format_args!("amigo={} desconectado", peer.label()));
        Ok(())
    }

    async fn run_video_sender(
        conn: Connection,
        mut rx: mpsc::Receiver<MediaFrame>,
        peer: Arc<PeerInvite>,
        kf_trigger: Arc<dyn Fn() + Send + Sync>,
        stop: &mut watch::Receiver<bool>,
    ) {
        let mut current: Option<(u64, iroh::endpoint::SendStream)> = None;
        let mut prev_stream: Option<iroh::endpoint::SendStream> = None;
        let mut skip_until_keyframe = true;
        let tagged = peer.reads_tagged_video();
        loop {
            let frame = tokio::select! {
                _ = stop.changed() => break,
                item = rx.recv() => match item {
                    Some(f) => f,
                    None => break,
                }
            };
            if skip_until_keyframe && !frame.keyframe {
                continue;
            }
            if !frame.keyframe && current.is_some() && rx.len() > 30 {
                // Severe congestion backlog (>500ms at 60fps): drop delta frames so audio
                // keeps QUIC priority and jump cleanly to the next keyframe.
                if let Some(mut older) = prev_stream.take() {
                    let _ = older.reset(1u32.into());
                }
                if let Some((_, mut old)) = current.take() {
                    let _ = old.reset(1u32.into());
                }
                skip_until_keyframe = true;
                (kf_trigger)();
                continue;
            }
            if frame.keyframe {
                skip_until_keyframe = false;
                if let Some(mut older) = prev_stream.take() {
                    let _ = older.reset(1u32.into());
                }
                if let Some((_, mut prev)) = current.take() {
                    let _ = prev.finish();
                    prev_stream = Some(prev);
                }
                if let Ok(mut t) = peer.telemetry.try_lock() {
                    t.sent_groups_local += 1;
                }
                match timeout(GOP_OPEN_TIMEOUT, conn.open_uni()).await {
                    Ok(Ok(mut stream)) => {
                        let _ = stream.set_priority(VIDEO_PRIORITY);
                        let format = frame.format.unwrap_or(VideoFormat::H264);
                        if write_video_header(&mut stream, tagged, format, frame.group_id)
                            .await
                            .is_ok()
                        {
                            current = Some((frame.group_id, stream));
                        } else {
                            skip_until_keyframe = true;
                            continue;
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {
                        // No stream credit: the viewer's backlog is not draining.
                        // Drop this GOP like a write timeout instead of blocking
                        // every later frame behind it.
                        if let Ok(mut t) = peer.telemetry.try_lock() {
                            t.lost_groups_local += 1;
                        }
                        skip_until_keyframe = true;
                        (kf_trigger)();
                        continue;
                    }
                }
            }
            let Some((group_id, stream)) = current.as_mut() else {
                skip_until_keyframe = true;
                continue;
            };
            if *group_id != frame.group_id {
                skip_until_keyframe = true;
                continue;
            }
            let res = timeout(
                GOP_WRITE_TIMEOUT,
                write_object(
                    stream,
                    frame.object_id,
                    frame.pts_ms,
                    frame.keyframe,
                    &frame.payload,
                ),
            )
            .await;
            if !matches!(res, Ok(Ok(()))) {
                if let Some(mut older) = prev_stream.take() {
                    let _ = older.reset(1u32.into());
                }
                if let Some((_, mut old)) = current.take() {
                    let _ = old.reset(1u32.into());
                }
                if let Ok(mut t) = peer.telemetry.try_lock() {
                    t.lost_groups_local += 1;
                }
                skip_until_keyframe = true;
                (kf_trigger)();
            }
        }
        if let Some(mut older) = prev_stream.take() {
            let _ = older.reset(1u32.into());
        }
        if let Some((_, mut prev)) = current.take() {
            let _ = prev.finish();
        }
    }

    async fn run_audio_sender(
        conn: Connection,
        mut rx: mpsc::Receiver<MediaFrame>,
        stop: &mut watch::Receiver<bool>,
    ) {
        let mut current: Option<(u64, iroh::endpoint::SendStream)> = None;
        let mut dropped_group = None;
        loop {
            let frame = tokio::select! {
                _ = stop.changed() => break,
                item = rx.recv() => match item {
                    Some(f) => f,
                    None => break,
                }
            };
            if dropped_group == Some(frame.group_id) {
                continue;
            }
            if frame.object_id == 0 || current.as_ref().is_none_or(|(g, _)| *g != frame.group_id) {
                if let Some((_, mut prev)) = current.take() {
                    let _ = prev.finish();
                }
                match timeout(AUDIO_WRITE_TIMEOUT, conn.open_uni()).await {
                    Ok(Ok(mut stream)) => {
                        let _ = stream.set_priority(AUDIO_PRIORITY);
                        if write_uni_header(&mut stream, TRACK_AUDIO, frame.group_id)
                            .await
                            .is_ok()
                        {
                            current = Some((frame.group_id, stream));
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {
                        // No stream credit: drop this 100 ms group rather than
                        // queueing every later frame behind it.
                        dropped_group = Some(frame.group_id);
                        continue;
                    }
                }
            }
            if let Some((_, stream)) = current.as_mut() {
                let res = timeout(
                    AUDIO_WRITE_TIMEOUT,
                    write_object(
                        stream,
                        frame.object_id,
                        frame.pts_ms,
                        frame.keyframe,
                        &frame.payload,
                    ),
                )
                .await;
                if !matches!(res, Ok(Ok(()))) {
                    if let Some((_, mut old)) = current.take() {
                        let _ = old.reset(2u32.into());
                    }
                }
            }
        }
        if let Some((_, mut prev)) = current.take() {
            let _ = prev.finish();
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}

pub struct SubscriberState {
    pub state: AtomicU8,
    pub error: Mutex<Option<String>>,
    pub keyframe_needed: AtomicBool,
    pub keyframe_notify: Arc<tokio::sync::Notify>,
    pub decoded_fps: AtomicU32,
    pub buffer_ms: AtomicU32,
    pub acked_bytes: AtomicU64,
    pub acked_frames: AtomicU64,
    pub dropped_groups: AtomicU64,
    pub keyframes_rx: AtomicU64,
    pub last_kf_rx: Mutex<Option<Instant>>,
    /// Presentation time of the newest video frame received, plus one
    /// (0 = none yet), reported to the publisher with the telemetry.
    pub newest_video_pts: AtomicU64,
    pub network: metrics::SharedNetwork,
    stop: watch::Sender<bool>,
}

impl SubscriberState {
    pub fn conn_state(&self) -> ConnState {
        ConnState::from_u8(self.state.load(Relaxed))
    }

    pub fn request_keyframe(&self) {
        self.keyframe_needed.store(true, Relaxed);
        self.keyframe_notify.notify_one();
    }

    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }
}

impl Drop for SubscriberState {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

pub struct SubscriberCallbacks {
    /// A video frame: its format, presentation time, whether it is a
    /// keyframe, and its payload.
    pub on_video: Arc<dyn Fn(VideoFormat, u64, bool, Vec<u8>) + Send + Sync>,
    pub on_audio: Arc<dyn Fn(u64, Vec<u8>) + Send + Sync>,
}

pub fn spawn_subscriber(
    offer: MoqOffer,
    lan: bool,
    nick: String,
    log: Diagnostics,
    network: metrics::SharedNetwork,
    decodes: Vec<VideoFormat>,
    callbacks: SubscriberCallbacks,
) -> Result<Arc<SubscriberState>> {
    let handle = runtime()?;
    let (stop, mut stop_rx) = watch::channel(false);
    let state = Arc::new(SubscriberState {
        state: AtomicU8::new(ConnState::Connecting as u8),
        error: Mutex::new(None),
        keyframe_needed: AtomicBool::new(false),
        keyframe_notify: Arc::new(tokio::sync::Notify::new()),
        decoded_fps: AtomicU32::new(0),
        buffer_ms: AtomicU32::new(if lan { 35 } else { 85 }),
        acked_bytes: AtomicU64::new(0),
        acked_frames: AtomicU64::new(0),
        dropped_groups: AtomicU64::new(0),
        keyframes_rx: AtomicU64::new(0),
        last_kf_rx: Mutex::new(None),
        newest_video_pts: AtomicU64::new(0),
        network,
        stop,
    });

    let sub = state.clone();
    let id = offer.stream_id.simple().to_string()[..8].to_owned();
    // The format of `TRACK_VIDEO`, all an older publisher sends.
    let legacy_format = VideoFormat::from_name(&offer.codec);
    handle.spawn(async move {
        let endpoint = match bind_endpoint(lan, false).await {
            Ok(ep) => ep,
            Err(err) => {
                *sub.error.lock().unwrap() = Some(format!("{err:#}"));
                sub.state.store(ConnState::Failed as u8, Relaxed);
                return;
            }
        };
        let conn = match timeout(Duration::from_secs(20), endpoint.connect(offer.addr.clone(), ALPN)).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                *sub.error.lock().unwrap() = Some(format!("Falha ao conectar via MoQ/Iroh: {err:#}"));
                sub.state.store(ConnState::Failed as u8, Relaxed);
                endpoint.close().await;
                return;
            }
            Err(_) => {
                *sub.error.lock().unwrap() = Some("Tempo limite ao conectar na transmissão via MoQ.".into());
                sub.state.store(ConnState::Failed as u8, Relaxed);
                endpoint.close().await;
                return;
            }
        };

        let Ok((mut ctrl_send, mut ctrl_recv)) = conn.open_bi().await else {
            *sub.error.lock().unwrap() = Some("Falha ao abrir canal de controle MoQ.".into());
            sub.state.store(ConnState::Failed as u8, Relaxed);
            endpoint.close().await;
            return;
        };
        let _ = ctrl_send.set_priority(i32::MAX);
        if write_control(
            &mut ctrl_send,
            &ControlMsg::Subscribe {
                stream_id: offer.stream_id,
                token: offer.token,
                nick,
                decoders: Some(decodes.iter().map(|format| format.name().to_owned()).collect()),
            },
        )
        .await
        .is_err()
        {
            *sub.error.lock().unwrap() = Some("Falha ao enviar assinatura MoQ.".into());
            sub.state.store(ConnState::Failed as u8, Relaxed);
            endpoint.close().await;
            return;
        }

        let connected_route = selected_route(&conn);
        match timeout(Duration::from_secs(10), read_control(&mut ctrl_recv)).await {
            Ok(Ok(ControlMsg::SubscribeOk { .. })) => {
                sub.state.store(ConnState::Connected as u8, Relaxed);
                log.info(
                    "moq",
                    format_args!(
                        "amigo={id} conectado via QUIC/MoQ · rota={}",
                        route_label(connected_route),
                    ),
                );
            }
            Ok(Ok(ControlMsg::SubscribeError { message })) => {
                *sub.error.lock().unwrap() = Some(message);
                sub.state.store(ConnState::Failed as u8, Relaxed);
                endpoint.close().await;
                return;
            }
            _ => {
                *sub.error.lock().unwrap() = Some("Transmissor não respondeu ao handshake MoQ.".into());
                sub.state.store(ConnState::Failed as u8, Relaxed);
                endpoint.close().await;
                return;
            }
        }

        let latest_video_group = Arc::new(AtomicU64::new(0));
        let mut telemetry_tick = tokio::time::interval(Duration::from_secs(1));
        let mut prev_bytes = 0u64;
        let mut prev_tick = Instant::now();
        let mut prev_groups_seen = 0u64;
        let mut prev_dropped = 0u64;
        let mut last_kf_sent = Instant::now() - Duration::from_secs(10);
        let mut kf_backoff_ms = 300u64;
        let session_start = Instant::now();
        let mut route_log = RouteLog::new(session_start, connected_route);

        loop {
            let kf_recently_received = sub
                .last_kf_rx
                .lock()
                .ok()
                .and_then(|t| *t)
                .is_some_and(|t| t.elapsed() < Duration::from_secs(1));
            if kf_recently_received && last_kf_sent.elapsed() >= Duration::from_secs(5) {
                kf_backoff_ms = 300;
            }
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() {
                        break;
                    }
                }
                _ = sub.keyframe_notify.notified() => {
                    if !kf_recently_received
                        && last_kf_sent.elapsed() >= Duration::from_millis(kf_backoff_ms)
                        && sub.keyframe_needed.swap(false, Relaxed)
                    {
                        last_kf_sent = Instant::now();
                        let mins = (session_start.elapsed().as_secs_f64() / 60.0).max(1.0 / 60.0);
                        let kf_per_min = sub.keyframes_rx.load(Relaxed) as f64 / mins;
                        log.info(
                            "moq",
                            format_args!(
                                "amigo={id} · RequestKeyframe imediato (buffer_ms={}, dropped_groups={}, cooldown_ms={kf_backoff_ms}, kf_per_min={kf_per_min:.1})",
                                sub.buffer_ms.load(Relaxed),
                                sub.dropped_groups.load(Relaxed),
                            ),
                        );
                        kf_backoff_ms = (kf_backoff_ms * 2).min(2400);
                        if write_control(&mut ctrl_send, &ControlMsg::RequestKeyframe).await.is_err() {
                            break;
                        }
                    }
                }
                _ = telemetry_tick.tick() => {
                    let buffer_ms = sub.buffer_ms.load(Relaxed);
                    let dropped = sub.dropped_groups.load(Relaxed);
                    let dropped_increased = dropped > prev_dropped;
                    let high_buffer = buffer_ms > BUFFER_KEYFRAME_THRESHOLD_MS;
                    let req_kf = !kf_recently_received
                        && (sub.keyframe_needed.swap(false, Relaxed) || dropped_increased || high_buffer)
                        && last_kf_sent.elapsed() >= Duration::from_millis(kf_backoff_ms);
                    if req_kf {
                        last_kf_sent = Instant::now();
                        let mins = (session_start.elapsed().as_secs_f64() / 60.0).max(1.0 / 60.0);
                        let kf_per_min = sub.keyframes_rx.load(Relaxed) as f64 / mins;
                        log.info(
                            "moq",
                            format_args!(
                                "amigo={id} · RequestKeyframe (buffer_ms={buffer_ms}, dropped_groups={dropped}, cooldown_ms={kf_backoff_ms}, kf_per_min={kf_per_min:.1})"
                            ),
                        );
                        kf_backoff_ms = (kf_backoff_ms * 2).min(2400);
                    }
                    // Newest frame first: every frame up to it is already counted.
                    let newest_pts_ms = sub.newest_video_pts.load(Relaxed).checked_sub(1);
                    let acked_bytes = sub.acked_bytes.load(Relaxed);
                    let acked_frames = sub.acked_frames.load(Relaxed);
                    let msg = ControlMsg::Telemetry {
                        decoded_fps: sub.decoded_fps.load(Relaxed),
                        buffer_ms,
                        acked_bytes,
                        acked_frames,
                        dropped_groups: dropped,
                        request_keyframe: req_kf,
                        newest_pts_ms,
                    };
                    if write_control(&mut ctrl_send, &msg).await.is_err() {
                        break;
                    }
                    let dt = prev_tick.elapsed().as_secs_f64().max(0.1);
                    let delta_bytes = acked_bytes.saturating_sub(prev_bytes);
                    prev_bytes = acked_bytes;
                    prev_tick = Instant::now();
                    let cur_groups = latest_video_group.load(Relaxed);
                    let delta_groups = cur_groups.saturating_sub(prev_groups_seen);
                    let delta_drop = dropped.saturating_sub(prev_dropped);
                    prev_groups_seen = cur_groups;
                    prev_dropped = dropped;
                    let loss_frac = if delta_groups + delta_drop > 0 {
                        Some((delta_drop as f64 / (delta_groups + delta_drop) as f64).clamp(0.0, 1.0))
                    } else {
                        Some(0.0)
                    };
                    let rtt_ms = selected_path_rtt_ms(&conn);
                    if let Ok(mut net) = sub.network.lock() {
                        net.sampled_at = Some(Instant::now());
                        net.kbps = Some(((delta_bytes as f64 * 8.0 / dt) / 1000.0).round() as u32);
                        net.video.bytes = Some(acked_bytes);
                        net.video.packets = Some(acked_frames);
                        net.video.lost_packets = Some(dropped as i64);
                        net.video.fraction_lost = loss_frac;
                        net.video.rtt_ms = rtt_ms;
                        net.video.jitter_ms = rtt_ms.map(|r| (r * 0.1).min(50.0));
                    }
                    if let Some(report) = route_log.observe(Instant::now(), selected_route(&conn)) {
                        log.info(
                            "moq",
                            format_args!(
                                "amigo={id} · {} · fps decodificado={} · recebendo {} kb/s",
                                describe_route(report, rtt_ms),
                                sub.decoded_fps.load(Relaxed),
                                (delta_bytes as f64 * 8.0 / dt / 1000.0).round() as u32,
                            ),
                        );
                    }
                }
                uni = conn.accept_uni() => {
                    let Ok(mut recv) = uni else { break };
                    let sub_c = sub.clone();
                    let cb_v = callbacks.on_video.clone();
                    let cb_a = callbacks.on_audio.clone();
                    let latest_vg = latest_video_group.clone();
                    tokio::spawn(async move {
                        let Ok((track, group_id)) = read_uni_header(&mut recv).await else {
                            return;
                        };
                        let format = match track {
                            TRACK_VIDEO => legacy_format,
                            TRACK_VIDEO_TAGGED => {
                                let mut id = [0u8; 1];
                                if recv.read_exact(&mut id).await.is_err() {
                                    return;
                                }
                                format_from_id(id[0])
                            }
                            _ => None,
                        };
                        if let Some(format) = format {
                            let prev = latest_vg.fetch_max(group_id, Relaxed);
                            if group_id < prev {
                                return;
                            }
                            let mut received_any = false;
                            while let Ok(Some((_, pts_ms, keyframe, payload))) = read_object(&mut recv).await {
                                let latest = latest_vg.load(Relaxed);
                                if latest > group_id + 1 {
                                    // Two or more GOPs behind: genuinely stale, drop and request keyframe.
                                    sub_c.dropped_groups.fetch_add(1, Relaxed);
                                    sub_c.request_keyframe();
                                    return;
                                }
                                if latest > group_id {
                                    // Normal QUIC overlap: next GOP just opened while previous GOP's
                                    // trailing frame arrived; discard quietly without counting loss.
                                    return;
                                }
                                received_any = true;
                                sub_c.acked_bytes.fetch_add(payload.len() as u64, Relaxed);
                                // Counted before it becomes the newest frame, so a
                                // report never claims a frame it has not counted.
                                sub_c.acked_frames.fetch_add(1, Relaxed);
                                sub_c.newest_video_pts.fetch_max(pts_ms + 1, Relaxed);
                                if keyframe {
                                    sub_c.keyframes_rx.fetch_add(1, Relaxed);
                                    if let Ok(mut t) = sub_c.last_kf_rx.lock() {
                                        *t = Some(Instant::now());
                                    }
                                }
                                (cb_v)(format, pts_ms, keyframe, payload);
                            }
                            if !received_any && latest_vg.load(Relaxed) > group_id + 1 {
                                sub_c.dropped_groups.fetch_add(1, Relaxed);
                                sub_c.request_keyframe();
                            }
                        } else if track == TRACK_AUDIO {
                            while let Ok(Some((_, pts_ms, _, payload))) = read_object(&mut recv).await {
                                sub_c.acked_bytes.fetch_add(payload.len() as u64, Relaxed);
                                (cb_a)(pts_ms, payload);
                            }
                        }
                    });
                }
            }
        }

        if sub.conn_state() == ConnState::Connected {
            sub.state.store(ConnState::Disconnected as u8, Relaxed);
        }
        conn.close(0u32.into(), b"closed");
        endpoint.close().await;
    });

    Ok(state)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(unix)]
    fn process_cpu_ms() -> f64 {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
            let u = unsafe { usage.assume_init() };
            let user = u.ru_utime.tv_sec as f64 * 1000.0 + u.ru_utime.tv_usec as f64 / 1000.0;
            let sys = u.ru_stime.tv_sec as f64 * 1000.0 + u.ru_stime.tv_usec as f64 / 1000.0;
            user + sys
        } else {
            0.0
        }
    }

    #[cfg(not(unix))]
    fn process_cpu_ms() -> f64 {
        0.0
    }

    /// A publisher-side connection to `viewer`, which dials it like the app does.
    async fn publisher_connection_to(viewer: &Endpoint) -> Result<(Endpoint, Connection, Connection)> {
        let publisher = bind_endpoint(true, true).await?;
        let accepted = async {
            let incoming = publisher.accept().await.context("no incoming connection")?;
            anyhow::Ok(incoming.await?)
        };
        let (dialed, accepted) = tokio::join!(viewer.connect(publisher.addr(), ALPN), accepted);
        let (viewer_conn, publisher_conn) = (dialed?, accepted?);
        Ok((publisher, publisher_conn, viewer_conn))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_viewer_slow_to_drain_does_not_stall_30_s_of_audio_groups() -> Result<()> {
        let viewer = bind_endpoint(true, false).await?;
        // The viewer never gets to read these streams (a relayed path whose
        // backlog takes 10+ s to drain), so none returns its stream credit.
        let (_publisher, conn, _viewer_conn) = publisher_connection_to(&viewer).await?;

        let audio_groups_in_30_s = 30 * 1000 / (AUDIO_GROUP_FRAMES as u64 * 20);
        for group in 0..audio_groups_in_30_s {
            let mut stream = timeout(Duration::from_secs(1), conn.open_uni())
                .await
                .map_err(|_| anyhow::anyhow!("open_uni stalled after {group} audio groups"))??;
            write_uni_header(&mut stream, TRACK_AUDIO, group).await?;
            stream.finish()?;
        }
        Ok(())
    }

    fn test_peer() -> Arc<PeerInvite> {
        let (stop, _) = watch::channel(false);
        Arc::new(PeerInvite {
            id: Uuid::new_v4(),
            token: Uuid::new_v4(),
            created: Instant::now(),
            nick: Mutex::new(None),
            state: AtomicU8::new(ConnState::Connected as u8),
            ended_at: Mutex::new(None),
            telemetry: Mutex::new(PeerTelemetry::default()),
            video_tx: Mutex::new(None),
            audio_tx: Mutex::new(None),
            decoders: Mutex::new(None),
            offered: Some(VideoFormat::H264),
            stop,
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_video_sender_without_stream_credit_drops_the_gop_instead_of_hanging() -> Result<()> {
        // A viewer that grants a single uni stream and never reads it.
        let transport = QuicTransportConfig::builder()
            .max_concurrent_uni_streams(VarInt::from_u32(1))
            .build();
        let viewer = Endpoint::builder(presets::Minimal)
            .transport_config(transport)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await?;
        let (_publisher, conn, _viewer_conn) = publisher_connection_to(&viewer).await?;
        let peer = test_peer();
        let keyframe_requests = Arc::new(AtomicU64::new(0));
        let (tx, rx) = mpsc::channel(64);
        let sender = tokio::spawn({
            let (peer, requests) = (peer.clone(), keyframe_requests.clone());
            let mut stop = peer.stop.subscribe();
            async move {
                let request: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    requests.fetch_add(1, Relaxed);
                });
                Publisher::run_video_sender(conn, rx, peer, request, &mut stop).await;
            }
        });

        for group_id in 0..3u64 {
            for object_id in 0..3u32 {
                tx.send(MediaFrame {
                    track: TRACK_VIDEO,
                    format: Some(VideoFormat::H264),
                    group_id,
                    object_id,
                    pts_ms: group_id * 1000 + u64::from(object_id) * 16,
                    keyframe: object_id == 0,
                    payload: Arc::from(vec![0u8; 1_000]),
                })
                .await?;
            }
        }
        drop(tx);

        timeout(Duration::from_secs(15), sender)
            .await
            .context("the video sender hung waiting for stream credit")??;
        assert!(peer.telemetry.lock().unwrap().lost_groups_local >= 1);
        assert!(keyframe_requests.load(Relaxed) >= 1);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_audio_sender_without_stream_credit_drops_groups_instead_of_hanging() -> Result<()> {
        let transport = QuicTransportConfig::builder()
            .max_concurrent_uni_streams(VarInt::from_u32(1))
            .build();
        let viewer = Endpoint::builder(presets::Minimal)
            .transport_config(transport)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await?;
        let (_publisher, conn, _viewer_conn) = publisher_connection_to(&viewer).await?;
        let peer = test_peer();
        let (tx, rx) = mpsc::channel(64);
        let sender = tokio::spawn({
            let mut stop = peer.stop.subscribe();
            async move { Publisher::run_audio_sender(conn, rx, &mut stop).await }
        });

        for group_id in 0..3u64 {
            for object_id in 0..AUDIO_GROUP_FRAMES as u32 {
                tx.send(MediaFrame {
                    track: TRACK_AUDIO,
                    format: None,
                    group_id,
                    object_id,
                    pts_ms: (group_id * AUDIO_GROUP_FRAMES as u64 + u64::from(object_id)) * 20,
                    keyframe: false,
                    payload: Arc::from(vec![0u8; 160]),
                })
                .await?;
            }
        }
        drop(tx);

        timeout(Duration::from_secs(10), sender)
            .await
            .context("the audio sender hung waiting for stream credit")??;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn in_process_moq_loopback_baseline() -> Result<()> {
        let secs = std::env::var("JANJINHA_LOOPBACK_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(2)
            .clamp(1, 600);
        let total_frames = secs * 60;
        let temp_dir = std::env::temp_dir().join(format!("janjinha-bench-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));

        init_runtime(Handle::current());
        let kf_count = Arc::new(AtomicU64::new(0));
        let kf_clone = kf_count.clone();
        let pub_log = log.clone();
        let publisher = tokio::task::spawn_blocking(move || {
            Publisher::start(
                Uuid::new_v4(),
                true,
                "H264".into(),
                1920,
                1080,
                60,
                true,
                pub_log,
                Arc::new(move || {
                    kf_clone.fetch_add(1, Relaxed);
                }),
            )
        })
        .await??;

        let offer = publisher.create_invite(4)?;
        let recv_video = Arc::new(AtomicU64::new(0));
        let recv_audio = Arc::new(AtomicU64::new(0));
        let latencies = Arc::new(Mutex::new(Vec::<u64>::with_capacity(total_frames as usize)));
        let t0 = Instant::now();
        let cpu0 = process_cpu_ms();

        let rv = recv_video.clone();
        let ra = recv_audio.clone();
        let lat = latencies.clone();
        let net: metrics::SharedNetwork = Default::default();
        let sub = spawn_subscriber(
            offer,
            true,
            "Loopback".into(),
            log.clone(),
            net.clone(),
            vec![VideoFormat::H264],
            SubscriberCallbacks {
                on_video: Arc::new(move |_, pts_ms, _, _| {
                    let now_ms = t0.elapsed().as_millis() as u64;
                    let e2e_ms = now_ms.saturating_sub(pts_ms);
                    if let Ok(mut list) = lat.lock() {
                        list.push(e2e_ms);
                    }
                    rv.fetch_add(1, Relaxed);
                }),
                on_audio: Arc::new(move |_, _| {
                    ra.fetch_add(1, Relaxed);
                }),
            },
        )?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while sub.conn_state() != ConnState::Connected {
            ensure!(Instant::now() < deadline, "MoQ loopback did not connect");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let connect_ms = t0.elapsed().as_secs_f64() * 1000.0;

        let send_start = Instant::now();
        let video_payload = vec![0xABu8; 8 * 1024];
        let audio_payload = vec![0xCDu8; 160];
        let mut expected_audio = 0u64;
        for i in 0..total_frames {
            let pts_ms = t0.elapsed().as_millis() as u64;
            publisher.push_video(
                VideoFormat::H264,
                pts_ms,
                i % 30 == 0,
                video_payload.clone(),
            );
            if i % 6 != 5 {
                publisher.push_audio(pts_ms, audio_payload.clone());
                expected_audio += 1;
            }
            let target = send_start + Duration::from_micros((i + 1) * 16_666);
            tokio::time::sleep_until(tokio::time::Instant::from_std(target)).await;
        }

        let wait_deadline = Instant::now() + Duration::from_secs(3);
        while recv_video.load(Relaxed) < total_frames && Instant::now() < wait_deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let total_elapsed = send_start.elapsed().as_secs_f64();
        let cpu_delta_ms = process_cpu_ms() - cpu0;
        let v_got = recv_video.load(Relaxed);
        let a_got = recv_audio.load(Relaxed);
        let rtt = net.lock().unwrap().video.rtt_ms;
        let fps = v_got as f64 / total_elapsed;
        let cpu_pct = (cpu_delta_ms / (t0.elapsed().as_secs_f64() * 1000.0)) * 100.0;

        let raw_lats = latencies.lock().unwrap().clone();
        let cp1 = raw_lats.first().copied();
        let cp100 = raw_lats.get(99).copied();
        let cp1000 = raw_lats.get(999).copied();
        let cp10000 = raw_lats.get(9999).copied();

        let mut sorted = raw_lats;
        sorted.sort_unstable();
        let p50 = percentile(&sorted, 50.0);
        let p99 = percentile(&sorted, 99.0);
        let max_lat = sorted.last().copied().unwrap_or(0);
        let hist = [
            sorted.iter().filter(|&&v| v < 5).count(),
            sorted.iter().filter(|&&v| (5..15).contains(&v)).count(),
            sorted.iter().filter(|&&v| (15..50).contains(&v)).count(),
            sorted.iter().filter(|&&v| (50..150).contains(&v)).count(),
            sorted.iter().filter(|&&v| v >= 150).count(),
        ];

        log.info(
            "baseline",
            format_args!(
                "secs={secs} connect_ms={connect_ms:.2} fps={fps:.1} rtt_ms={rtt:?} cpu_pct={cpu_pct:.1}% p50_ms={p50} p99_ms={p99} max_ms={max_lat} hist_lt5_5_15_50_150_ge150={hist:?} cp_1_100_1k_10k=({cp1:?},{cp100:?},{cp1000:?},{cp10000:?})"
            ),
        );
        println!(
            "BASELINE_MOQ_LOOPBACK secs={secs} connect_ms={connect_ms:.2} video={v_got}/{total_frames} audio={a_got}/{expected_audio} fps={fps:.1} rtt_ms={rtt:?} cpu_pct={cpu_pct:.1}% p50_ms={p50} p99_ms={p99} max_ms={max_lat} hist={hist:?} checkpoints=({cp1:?},{cp100:?},{cp1000:?},{cp10000:?})"
        );
        let _ = std::fs::remove_dir_all(&temp_dir);
        assert!(v_got * 100 >= total_frames * 98);
        assert!(a_got * 100 >= expected_audio * 98);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_viewer_on_a_clean_path_reports_no_frame_loss() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-delivery-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let pub_log = log.clone();
        let publisher = tokio::task::spawn_blocking(move || {
            Publisher::start(Uuid::new_v4(), true, "H264".into(), 1280, 720, 60, false, pub_log, Arc::new(|| {}))
        })
        .await??;
        let offer = publisher.create_invite(4)?;
        let sub = spawn_subscriber(
            offer,
            true,
            "Limpo".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H264],
            SubscriberCallbacks {
                on_video: Arc::new(|_, _, _, _| {}),
                on_audio: Arc::new(|_, _| {}),
            },
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while sub.conn_state() != ConnState::Connected {
            ensure!(Instant::now() < deadline, "MoQ loopback did not connect");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // The viewer joins mid-GOP: the 30 frames before the first keyframe
        // are never sent to it and must not count as lost.
        let t0 = Instant::now();
        let payload = vec![0xABu8; 6 * 1024];
        for i in 0..4 * 60 + 30 {
            let keyframe = i >= 30 && (i - 30) % 60 == 0;
            publisher.push_video(
                VideoFormat::H264,
                t0.elapsed().as_millis() as u64,
                keyframe,
                payload.clone(),
            );
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                t0 + Duration::from_micros((i + 1) * 16_666),
            ))
            .await;
        }
        tokio::time::sleep(Duration::from_millis(1_500)).await;

        let peers = publisher.peers_snapshot();
        let telemetry = peers[0].telemetry.lock().unwrap().clone();
        sub.stop();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);
        assert_eq!(telemetry.frame_loss, Some(0.0));
        assert_eq!(telemetry.loss_frac, Some(0.0));
        Ok(())
    }

    fn percentile(sorted: &[u64], pct: f64) -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let idx = ((sorted.len() as f64 - 1.0) * (pct / 100.0)).round() as usize;
        sorted[idx.min(sorted.len() - 1)]
    }

    #[test]
    fn peer_telemetry_recovers_after_transient_drops() {
        let mut t = PeerTelemetry::default();
        let t0 = Instant::now();
        t.sent_groups_local = 5;
        t.record_telemetry(t0, 30, 80, 100_000, 30, 0, Some(40.0), None);
        assert!(!t.is_locally_congested());

        t.record_local_drop();
        assert!(t.is_locally_congested());
        t.sent_groups_local = 8;
        t.record_telemetry(
            t0 + Duration::from_secs(2),
            30,
            150,
            150_000,
            60,
            2,
            Some(80.0),
            None,
        );
        assert!(t.loss_frac.is_some_and(|l| l > 0.0));

        // Drops stop and >3s elapses since last local drop.
        t.last_local_drop_at = Some(Instant::now() - Duration::from_secs(4));
        t.sent_groups_local = 12;
        t.record_telemetry(
            t0 + Duration::from_secs(4),
            30,
            60,
            250_000,
            90,
            2,
            Some(40.0),
            None,
        );
        assert!(!t.is_locally_congested());
        assert_eq!(t.loss_frac, Some(0.0));
    }

    #[test]
    fn a_viewer_that_gets_only_the_start_of_each_gop_reports_frame_loss() {
        // Every GOP is opened and none is dropped whole, yet only its first
        // 8 of 60 frames make it through (a relayed path, 0.22.11 logs).
        let mut t = PeerTelemetry::default();
        let t0 = Instant::now();
        let (mut received, mut newest) = (0, 0);
        for second in 0..3u64 {
            for frame in second * 60..(second + 1) * 60 {
                let pts_ms = frame * 1000 / 60;
                t.offered_video(pts_ms);
                if frame % 60 < 8 {
                    received += 1;
                    newest = pts_ms;
                }
            }
            t.sent_groups_local += 1;
            t.record_telemetry(
                t0 + Duration::from_secs(second),
                8,
                85,
                received * 1_000,
                received,
                0,
                Some(20.0),
                Some(newest),
            );
        }
        assert!(t.loss_frac.is_some_and(|loss| loss > 0.8), "{:?}", t.loss_frac);
    }

    /// A video frame as a viewer receives it.
    pub(crate) struct ReceivedFrame {
        pub group: u64,
        pub object: u32,
        pub keyframe: bool,
        pub payload: Vec<u8>,
    }

    /// Subscribes to `offer` as a 0.22.12 viewer does, which does not say
    /// what it decodes and knows only the legacy video track, and collects
    /// the video frames it gets.
    pub(crate) async fn watch_as_older_viewer(
        offer: MoqOffer,
        frames: Arc<Mutex<Vec<ReceivedFrame>>>,
    ) -> Result<()> {
        let endpoint = bind_endpoint(true, false).await?;
        let conn = endpoint.connect(offer.addr.clone(), ALPN).await?;
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let subscribe = format!(
            r#"{{"type":"subscribe","stream_id":"{}","token":"{}","nick":"Antigo"}}"#,
            offer.stream_id, offer.token
        );
        ctrl_send
            .write_all(&(subscribe.len() as u32).to_be_bytes())
            .await?;
        ctrl_send.write_all(subscribe.as_bytes()).await?;
        ensure!(matches!(
            read_control(&mut ctrl_recv).await?,
            ControlMsg::SubscribeOk { .. }
        ));
        while let Ok(mut recv) = conn.accept_uni().await {
            let frames = frames.clone();
            tokio::spawn(async move {
                let mut header = [0u8; 9];
                if recv.read_exact(&mut header).await.is_err() || header[0] != TRACK_VIDEO {
                    return;
                }
                let group = u64::from_be_bytes(header[1..].try_into().unwrap());
                while let Ok(Some((object, _, keyframe, payload))) = read_object(&mut recv).await {
                    frames.lock().unwrap().push(ReceivedFrame {
                        group,
                        object,
                        keyframe,
                        payload,
                    });
                }
            });
        }
        Ok(())
    }

    /// A broadcast that changes codec mid-stream (H.265, VP8, then H.264)
    /// must never hand a viewer a frame it cannot decode. An older viewer
    /// built its decoder for the codec its invite named (H.264) and would
    /// feed it H.265 or VP8. Every payload names its format.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn each_viewer_gets_only_the_formats_it_decodes() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-formats-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let pub_log = log.clone();
        let publisher = tokio::task::spawn_blocking(move || {
            Publisher::start(Uuid::new_v4(), true, "H264".into(), 1280, 720, 60, false, pub_log, Arc::new(|| {}))
        })
        .await??;

        let newer_frames = Arc::new(Mutex::new(Vec::new()));
        let collected = newer_frames.clone();
        let newer = spawn_subscriber(
            publisher.create_invite(4)?,
            true,
            "Novo".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H265, VideoFormat::H264],
            SubscriberCallbacks {
                on_video: Arc::new(move |format, _, _, payload| {
                    collected.lock().unwrap().push((format, payload));
                }),
                on_audio: Arc::new(|_, _| {}),
            },
        )?;
        let older_frames = Arc::new(Mutex::new(Vec::new()));
        let older = tokio::spawn(watch_as_older_viewer(
            publisher.create_invite(4)?,
            older_frames.clone(),
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        while newer.conn_state() != ConnState::Connected
            || publisher
                .peers_snapshot()
                .iter()
                .any(|peer| peer.conn_state() != ConnState::Connected)
        {
            ensure!(Instant::now() < deadline, "the viewers did not connect");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let t0 = Instant::now();
        let mut sent = 0u64;
        for format in [VideoFormat::H265, VideoFormat::Vp8, VideoFormat::H264] {
            for frame in 0..60 {
                publisher.push_video(
                    format,
                    t0.elapsed().as_millis() as u64,
                    frame % 30 == 0,
                    format.name().as_bytes().to_vec(),
                );
                sent += 1;
                tokio::time::sleep_until(tokio::time::Instant::from_std(
                    t0 + Duration::from_micros(sent * 16_666),
                ))
                .await;
            }
        }
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        newer.stop();
        older.abort();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);

        let newer_frames = newer_frames.lock().unwrap();
        for format in [VideoFormat::H265, VideoFormat::H264] {
            assert!(
                newer_frames.iter().any(|(got, _)| *got == format),
                "the newer viewer got no {} frame",
                format.name()
            );
        }
        for (format, payload) in newer_frames.iter() {
            assert_ne!(*format, VideoFormat::Vp8, "the newer viewer got VP8");
            assert_eq!(payload.as_slice(), format.name().as_bytes());
        }
        let older_frames = older_frames.lock().unwrap();
        assert!(!older_frames.is_empty(), "the older viewer got no frame");
        for frame in older_frames.iter() {
            assert_eq!(
                frame.payload.as_slice(),
                b"H264",
                "the older viewer got a frame it cannot decode"
            );
        }
        Ok(())
    }

    /// `ControlMsg` as 0.22.11 and older know it.
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum OlderControlMsg {
        Subscribe {
            #[allow(dead_code)]
            nick: String,
        },
        Telemetry {
            #[allow(dead_code)]
            acked_frames: u64,
        },
    }

    #[test]
    fn subscribing_stays_compatible_with_older_publishers() -> Result<()> {
        let newer_viewer = serde_json::to_string(&ControlMsg::Subscribe {
            stream_id: Uuid::new_v4(),
            token: Uuid::new_v4(),
            nick: "Novo".into(),
            decoders: Some(vec!["AV1".into(), "H265".into()]),
        })?;
        assert!(matches!(
            serde_json::from_str::<OlderControlMsg>(&newer_viewer)?,
            OlderControlMsg::Subscribe { .. }
        ));
        Ok(())
    }

    #[test]
    fn telemetry_stays_compatible_with_older_peers() -> Result<()> {
        let older_viewer = r#"{"type":"telemetry","decoded_fps":60,"buffer_ms":85,"acked_bytes":1,"acked_frames":1,"dropped_groups":0,"request_keyframe":false}"#;
        assert!(matches!(
            serde_json::from_str::<ControlMsg>(older_viewer)?,
            ControlMsg::Telemetry { newest_pts_ms: None, .. }
        ));

        let newer_viewer = serde_json::to_string(&ControlMsg::Telemetry {
            decoded_fps: 60,
            buffer_ms: 85,
            acked_bytes: 1,
            acked_frames: 1,
            dropped_groups: 0,
            request_keyframe: false,
            newest_pts_ms: Some(1_000),
        })?;
        assert!(matches!(
            serde_json::from_str::<OlderControlMsg>(&newer_viewer)?,
            OlderControlMsg::Telemetry { .. }
        ));
        Ok(())
    }
}
