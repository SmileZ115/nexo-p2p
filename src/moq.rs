use std::{
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use janjinha_core::{
    codec::VideoFormat,
    delivery::{FrameDelivery, broadcast_loss},
    lag::{LagCap, LagChange, VideoFrame},
    route::{Route, RouteLog, RouteReport},
    simulcast::{Allocator, LowEncoder, Track, TrackSwitch, ViewerReport},
};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, RelayMode, RelayUrl,
    endpoint::{
        BindOpts, Connection, PathId, PortmapperConfig, QuicTransportConfig, VarInt,
        WeakConnectionHandle, presets,
    },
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
/// An idle connection between two room members, kept open so the room
/// learns the route between them (see `janjinha_core::probe`). It carries no
/// streams; older versions do not accept it.
pub const PROBE_ALPN: &[u8] = b"janjinha/probe/1";
/// How long dialing a probe may take: as long as a viewer's first dial.
const PROBE_DIAL_TIMEOUT: Duration = Duration::from_secs(20);
/// Probes this endpoint holds open for others at once; more are refused.
const MAX_INCOMING_PROBES: usize = 64;
/// The application close code of a probe its dialer no longer wants.
const PROBE_DONE: u32 = 0;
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
        /// Video formats this viewer and every friend it forwards the
        /// broadcast to decode (`VideoFormat::name`), so the broadcaster
        /// picks a codec they all play. Absent from 0.22.13 and older
        /// viewers; older publishers ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decoders: Option<Vec<String>>,
    },
    RequestKeyframe,
}

#[derive(Clone, Debug)]
pub struct MediaFrame {
    pub track: u8,
    /// Rendition of a simulcast broadcast a video frame belongs to; `Top`
    /// for audio and for a broadcast with a single rendition.
    pub rendition: Track,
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

    #[cfg_attr(test, allow(dead_code))]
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

/// Congestion control of the media connections this app sends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Congestion {
    /// noq's default, loss-based. Inside the relay's TCP tunnel it sees no
    /// loss and fills the relay's queue, seconds deep on a slow path.
    Cubic,
    /// Delay-based, so it should keep the relay's queue short, but noq
    /// still calls it experimental: only behind `JANJINHA_CC=bbr3` until a
    /// call over the relay shows it helps.
    Bbr3,
}

impl Congestion {
    /// The choice for this run, from `JANJINHA_CC` (read once).
    pub fn current() -> Self {
        static CHOICE: std::sync::OnceLock<Congestion> = std::sync::OnceLock::new();
        *CHOICE.get_or_init(|| Self::parse(std::env::var("JANJINHA_CC").ok().as_deref()))
    }

    fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("bbr3" | "bbr") => Self::Bbr3,
            _ => Self::Cubic,
        }
    }

    #[cfg_attr(test, allow(dead_code))]
    pub fn label(self) -> &'static str {
        match self {
            Self::Cubic => "cubic",
            Self::Bbr3 => "bbr3",
        }
    }
}

fn media_builder(lan: bool, accept_alpn: bool, congestion: Congestion) -> iroh::endpoint::Builder {
    let mut transport = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_concurrent_uni_streams(VarInt::from_u32(MAX_CONCURRENT_UNI_STREAMS))
        .send_window(if lan { 4 * 1024 * 1024 } else { 1_500_000 })
        .receive_window(VarInt::from_u32(if lan { 4 * 1024 * 1024 } else { 2 * 1024 * 1024 }))
        .stream_receive_window(VarInt::from_u32(if lan { 2 * 1024 * 1024 } else { 1024 * 1024 }));
    if congestion == Congestion::Bbr3 {
        transport = transport
            .congestion_controller_factory(Arc::new(noq_proto::congestion::Bbr3Config::default()));
    }
    let transport = transport.build();
    let mut builder = Endpoint::builder(presets::Minimal)
        .transport_config(transport)
        .relay_mode(if lan {
            RelayMode::Disabled
        } else {
            crate::room::internet_relays()
        });
    if lan {
        // A LAN-only session has no use for a router port open to the Internet.
        builder = builder.portmapper_config(PortmapperConfig::Disabled);
    } else {
        builder = builder.dns_resolver(hybrid_dns_resolver()).proxy_from_env();
    }
    if accept_alpn {
        builder = builder.alpns(vec![ALPN.to_vec(), PROBE_ALPN.to_vec()]);
    }
    builder
}

async fn wait_online(endpoint: &Endpoint, lan: bool) {
    if !lan {
        let _ = timeout(Duration::from_secs(4), endpoint.online()).await;
    }
}

pub async fn bind_endpoint(lan: bool, accept_alpn: bool) -> Result<Endpoint> {
    let endpoint = media_builder(lan, accept_alpn, Congestion::current())
        .bind()
        .await?;
    wait_online(&endpoint, lan).await;
    Ok(endpoint)
}

/// UDP ports of the media endpoint. They are saved so the next run binds the
/// same ones: a port the user forwarded on the router keeps working, and
/// behind a NAT that maps each destination to a different port iroh offers
/// `public IPv4:this port` as an extra candidate only when the port is fixed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaPorts {
    pub ipv4: Option<u16>,
    pub ipv6: Option<u16>,
}

/// Where the Internet media endpoint's ports are saved between runs.
#[cfg(not(test))]
const MEDIA_PORTS_FILE: &str = "midia.json";

/// The process's one iroh endpoint for media. Every broadcast accepts its
/// viewers on it and every subscription dials from it, so each pair of
/// friends hole-punches once and later connections between them reuse the
/// direct path instead of starting over on the relay.
pub struct MediaEndpoint {
    endpoint: Endpoint,
    lan: bool,
    publishers: Mutex<HashMap<Uuid, Weak<Publisher>>>,
    /// Every media connection, to tell which path each friend is on.
    /// Weak, so a finished connection is not kept open.
    links: Mutex<Vec<WeakConnectionHandle>>,
    /// The route last seen to each friend, and since when.
    routes: Mutex<HashMap<EndpointId, (Route, Instant)>>,
    /// Probes friends keep open to this endpoint right now.
    incoming_probes: AtomicUsize,
}

/// An idle connection to a friend's media endpoint, kept open so the room
/// learns the route between the two: it is listed in
/// [`MediaEndpoint::paths`] like any media connection, and iroh keeps trying
/// to move it to a direct path for as long as it is open. Dropping it closes
/// the connection.
pub struct PathProbe {
    conn: Connection,
    opened: Instant,
}

impl PathProbe {
    /// Resolves when the connection closes: the friend left, or the path
    /// died.
    pub async fn closed(&self) {
        self.conn.closed().await;
    }

    /// How long the probe has been open.
    pub fn held(&self) -> Duration {
        self.opened.elapsed()
    }
}

impl Drop for PathProbe {
    fn drop(&mut self) {
        self.conn.close(PROBE_DONE.into(), b"probe done");
    }
}

/// The path this app's media takes to one friend's media endpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MediaPath {
    pub remote: EndpointId,
    pub route: Route,
    pub rtt_ms: Option<f64>,
    /// Since when the path has been on `route`, as this endpoint saw it.
    pub since: Instant,
    /// What this app's broadcasts delivered to that friend lately, as the
    /// friend reported it; `None` when it watches none of them.
    pub goodput_kbps: Option<u32>,
}

#[cfg(not(test))]
static LAN_MEDIA: tokio::sync::OnceCell<Arc<MediaEndpoint>> = tokio::sync::OnceCell::const_new();
#[cfg(not(test))]
static INTERNET_MEDIA: tokio::sync::OnceCell<Arc<MediaEndpoint>> =
    tokio::sync::OnceCell::const_new();

impl MediaEndpoint {
    /// Binds a media endpoint on `ports` (a port of 0 or `None` picks a free
    /// one) and starts accepting viewers for the broadcasts registered on it.
    pub async fn bind(lan: bool, ports: MediaPorts, log: Diagnostics) -> Result<Arc<Self>> {
        Self::bind_with(lan, ports, Congestion::current(), log).await
    }

    /// [`Self::bind`] with a given congestion control.
    pub async fn bind_with(
        lan: bool,
        ports: MediaPorts,
        congestion: Congestion,
        log: Diagnostics,
    ) -> Result<Arc<Self>> {
        let endpoint = bind_media(lan, ports, congestion, &log).await?;
        let media = Arc::new(Self {
            endpoint: endpoint.clone(),
            lan,
            publishers: Mutex::new(HashMap::new()),
            links: Mutex::new(Vec::new()),
            routes: Mutex::new(HashMap::new()),
            incoming_probes: AtomicUsize::new(0),
        });
        let weak = Arc::downgrade(&media);
        tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                let Some(media) = weak.upgrade() else { break };
                let log = log.clone();
                tokio::spawn(async move {
                    if let Err(err) = media.serve_incoming(incoming).await {
                        log.warn("moq", format_args!("Conexão MoQ encerrada · {err:#}"));
                    }
                });
            }
        });
        Ok(media)
    }

    /// The process's media endpoint for `lan`, bound on first use. The
    /// Internet one reopens on the ports it used last time.
    pub async fn shared(lan: bool, log: &Diagnostics) -> Result<Arc<Self>> {
        // Each test runs its own Tokio runtime, and an endpoint's tasks die
        // with the runtime that bound it: tests get a fresh endpoint per call.
        #[cfg(test)]
        return Self::bind(lan, MediaPorts::default(), log.clone()).await;
        #[cfg(not(test))]
        {
            let cell = if lan { &LAN_MEDIA } else { &INTERNET_MEDIA };
            cell.get_or_try_init(|| Self::open_saved(lan, log))
                .await
                .cloned()
        }
    }

    /// The process's media endpoint for `lan`, if it is already open.
    pub fn current(lan: bool) -> Option<Arc<Self>> {
        #[cfg(test)]
        return {
            let _ = lan;
            None
        };
        #[cfg(not(test))]
        if lan { &LAN_MEDIA } else { &INTERNET_MEDIA }
            .get()
            .cloned()
    }

    #[cfg(not(test))]
    async fn open_saved(lan: bool, log: &Diagnostics) -> Result<Arc<Self>> {
        let saved: MediaPorts = if lan {
            MediaPorts::default()
        } else {
            crate::preferences::read_config(MEDIA_PORTS_FILE)
        };
        let media = Self::bind(lan, saved, log.clone()).await?;
        let ports = media.ports();
        log.info(
            "moq",
            format_args!(
                "Ponto de mídia aberto · porta UDP IPv4={} · IPv6={} · modo={} · controle={}",
                ports.ipv4.map_or_else(|| "—".to_owned(), |p| p.to_string()),
                ports.ipv6.map_or_else(|| "—".to_owned(), |p| p.to_string()),
                if lan { "LAN" } else { "Internet" },
                Congestion::current().label(),
            ),
        );
        if !lan && ports != saved {
            if let Err(err) = crate::preferences::write_config(MEDIA_PORTS_FILE, &ports) {
                log.warn("moq", format_args!("Não foi possível salvar as portas de mídia · {err}"));
            }
        }
        Ok(media)
    }

    pub fn id(&self) -> EndpointId {
        self.endpoint.id()
    }

    pub fn addr(&self) -> EndpointAddr {
        self.endpoint.addr()
    }

    pub fn lan(&self) -> bool {
        self.lan
    }

    /// The relay this endpoint is reachable at, once it has one: what a
    /// friend needs to dial it (iroh learns the direct addresses over the
    /// relayed connection and hole-punches from there).
    pub fn relay_url(&self) -> Option<RelayUrl> {
        self.endpoint.addr().relay_urls().next().cloned()
    }

    /// Opens a path probe to a friend's media endpoint.
    pub async fn probe(&self, friend: EndpointAddr) -> Result<PathProbe> {
        let conn = timeout(PROBE_DIAL_TIMEOUT, self.endpoint.connect(friend, PROBE_ALPN))
            .await
            .context("tempo esgotado")??;
        self.track(&conn);
        Ok(PathProbe {
            conn,
            opened: Instant::now(),
        })
    }

    pub fn ports(&self) -> MediaPorts {
        let sockets = self.endpoint.bound_sockets();
        MediaPorts {
            ipv4: sockets.iter().find(|a| a.is_ipv4()).map(|a| a.port()),
            ipv6: sockets.iter().find(|a| a.is_ipv6()).map(|a| a.port()),
        }
    }

    /// iroh's network probe for this endpoint: `None` until its first run,
    /// then the latest one (it reruns when the network changes).
    pub fn net_report(
        &self,
    ) -> impl iroh::Watcher<Value = Option<iroh::unstable_net_report::NetReport>> + use<> {
        self.endpoint.net_report()
    }

    pub async fn close(&self) {
        self.endpoint.close().await;
    }

    fn track(&self, conn: &Connection) {
        let mut links = self.links.lock().unwrap();
        links.retain(|link| {
            link.upgrade()
                .is_some_and(|conn| conn.close_reason().is_none())
        });
        links.push(conn.weak_handle());
    }

    #[cfg(test)]
    fn connections(&self) -> Vec<Connection> {
        let links = self.links.lock().unwrap();
        links.iter().filter_map(WeakConnectionHandle::upgrade).collect()
    }

    /// The path to each friend this endpoint has an open media connection
    /// with. Two connections to one friend (each watching the other) share
    /// the path; the better report wins.
    pub fn paths(&self) -> Vec<MediaPath> {
        let now = Instant::now();
        let goodput = self.goodput();
        let mut paths: Vec<MediaPath> = Vec::new();
        let mut links = self.links.lock().unwrap();
        links.retain(|link| {
            let Some(conn) = link.upgrade().filter(|conn| conn.close_reason().is_none()) else {
                return false;
            };
            let remote = conn.remote_id();
            let path = MediaPath {
                remote,
                route: selected_route(&conn),
                rtt_ms: selected_path_rtt_ms(&conn),
                since: now,
                goodput_kbps: goodput.get(&remote).copied(),
            };
            match paths.iter_mut().find(|known| known.remote == path.remote) {
                Some(known) if better_path(&path, known) => *known = path,
                Some(_) => {}
                None => paths.push(path),
            }
            true
        });
        drop(links);
        let mut routes = self.routes.lock().unwrap();
        routes.retain(|remote, _| paths.iter().any(|path| path.remote == *remote));
        for path in &mut paths {
            let (route, since) = routes.entry(path.remote).or_insert((path.route, now));
            if *route != path.route {
                *route = path.route;
                *since = now;
            }
            path.since = *since;
        }
        paths
    }

    /// The rate each viewer of this endpoint's broadcasts reports
    /// receiving, summed per friend.
    fn goodput(&self) -> HashMap<EndpointId, u32> {
        let publishers: Vec<_> = self
            .publishers
            .lock()
            .unwrap()
            .values()
            .filter_map(Weak::upgrade)
            .collect();
        let mut goodput = HashMap::new();
        for peer in publishers.iter().flat_map(|publisher| publisher.peers_snapshot()) {
            let (Some(remote), Some(kbps)) = (peer.remote_id(), peer.telemetry.lock().unwrap().kbps)
            else {
                continue;
            };
            *goodput.entry(remote).or_insert(0) += kbps;
        }
        goodput
    }

    fn register(&self, publisher: &Arc<Publisher>) {
        let mut publishers = self.publishers.lock().unwrap();
        publishers.retain(|_, weak| weak.strong_count() > 0);
        publishers.insert(publisher.stream_id, Arc::downgrade(publisher));
    }

    fn unregister(&self, stream_id: Uuid) {
        self.publishers.lock().unwrap().remove(&stream_id);
    }

    /// Reads a viewer's `Subscribe` and hands the connection to the broadcast
    /// it names.
    async fn serve_incoming(&self, incoming: iroh::endpoint::Incoming) -> Result<()> {
        let conn = incoming.await?;
        if conn.alpn() == PROBE_ALPN {
            self.hold_probe(conn).await;
            return Ok(());
        }
        self.track(&conn);
        let (mut ctrl_send, mut ctrl_recv) = conn.accept_bi().await?;
        ctrl_send.set_priority(i32::MAX)?;
        let subscribe = timeout(Duration::from_secs(10), read_control(&mut ctrl_recv)).await??;
        let ControlMsg::Subscribe { stream_id, .. } = &subscribe else {
            bail!("Mensagem inicial inválida.");
        };
        let publisher = self
            .publishers
            .lock()
            .unwrap()
            .get(stream_id)
            .and_then(Weak::upgrade);
        let Some(publisher) = publisher else {
            let _ = write_control(
                &mut ctrl_send,
                &ControlMsg::SubscribeError {
                    message: "Esta transmissão terminou.".into(),
                },
            )
            .await;
            bail!("Inscrição MoQ para uma transmissão desconhecida.");
        };
        let log = publisher.log.clone();
        publisher.serve(conn, ctrl_send, ctrl_recv, subscribe, log).await
    }

    /// Keeps a friend's probe open, listed among the paths, until the friend
    /// closes it or the path dies.
    async fn hold_probe(&self, conn: Connection) {
        if self.incoming_probes.fetch_add(1, Relaxed) < MAX_INCOMING_PROBES {
            self.track(&conn);
            conn.closed().await;
        } else {
            conn.close(PROBE_DONE.into(), b"too many probes");
        }
        self.incoming_probes.fetch_sub(1, Relaxed);
    }
}

/// Direct beats relay beats unknown; on the same route the lower RTT wins.
fn better_path(candidate: &MediaPath, known: &MediaPath) -> bool {
    let rank = |route: Route| match route {
        Route::Direct => 2,
        Route::Relay => 1,
        Route::Unknown => 0,
    };
    match rank(candidate.route).cmp(&rank(known.route)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (candidate.rtt_ms, known.rtt_ms) {
            (Some(candidate), Some(known)) => candidate < known,
            (Some(_), None) => true,
            _ => false,
        },
    }
}

/// Binds the media endpoint on `ports`, or on free ports if they are taken
/// (another copy of the app, or a program that grabbed the port meanwhile).
async fn bind_media(
    lan: bool,
    ports: MediaPorts,
    congestion: Congestion,
    log: &Diagnostics,
) -> Result<Endpoint> {
    if ports.ipv4.is_some() || ports.ipv6.is_some() {
        // A socket closed a moment ago may not be free yet: try twice.
        for attempt in 1..=2 {
            let fixed = media_builder(lan, true, congestion)
                .clear_ip_transports()
                .bind_addr((Ipv4Addr::UNSPECIFIED, ports.ipv4.unwrap_or(0)))?
                .bind_addr_with_opts(
                    (Ipv6Addr::UNSPECIFIED, ports.ipv6.unwrap_or(0)),
                    BindOpts::default().set_is_required(false),
                )?
                .bind()
                .await;
            match fixed {
                Ok(endpoint) => {
                    wait_online(&endpoint, lan).await;
                    return Ok(endpoint);
                }
                Err(err) if attempt == 2 => log.warn(
                    "moq",
                    format_args!("Portas de mídia salvas indisponíveis, usando outras · {err}"),
                ),
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }
    let endpoint = media_builder(lan, true, congestion)
        .bind()
        .await
        .context("Não foi possível abrir o ponto de mídia.")?;
    wait_online(&endpoint, lan).await;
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
    /// The iroh endpoint the viewer dialed from, once it subscribed.
    pub remote: Mutex<Option<EndpointId>>,
    /// How far this viewer's video may queue up. Set when a viewer that
    /// says what it decodes subscribes: those always report the newest
    /// frame they received, which the cap needs.
    pub lag: Mutex<Option<LagCap>>,
    /// Which track of a simulcast broadcast this viewer is sent, and the
    /// group ids it sees.
    pub tracks: Mutex<TrackSwitch>,
    /// The format the invite named. A viewer that does not say what it
    /// decodes built its one decoder for this format.
    pub offered: Option<VideoFormat>,
    pub stop: watch::Sender<bool>,
}

impl PeerInvite {
    pub fn remote_id(&self) -> Option<EndpointId> {
        *self.remote.lock().unwrap()
    }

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

    /// Whether the lag cap lets `frame` go out to this viewer now.
    fn admits_video(&self, frame: &MediaFrame) -> bool {
        let mut lag = self.lag.lock().unwrap();
        let Some(lag) = lag.as_mut() else {
            return true;
        };
        lag.admit(
            Instant::now(),
            VideoFrame {
                group: frame.group_id,
                pts_ms: frame.pts_ms,
                keyframe: frame.keyframe,
                bytes: frame.payload.len(),
            },
        )
    }

    /// The video sender reset `group`'s stream, or never wrote it.
    fn abandoned_video(&self, group: u64) {
        if let Some(lag) = self.lag.lock().unwrap().as_mut() {
            lag.abandon(group);
        }
    }

    /// Rate this viewer's video is limited to, if the lag cap is engaged.
    fn capped_kbps(&self) -> Option<u32> {
        self.lag.lock().unwrap().as_ref()?.allowance_kbps()
    }
}

pub struct Publisher {
    pub stream_id: Uuid,
    media: Arc<MediaEndpoint>,
    log: Diagnostics,
    codec: Mutex<String>,
    width: AtomicU32,
    height: AtomicU32,
    fps: AtomicU32,
    has_audio: AtomicBool,
    peers: Arc<Mutex<Vec<Arc<PeerInvite>>>>,
    /// Forces a keyframe of the top track (through its pacer).
    keyframe_trigger: Arc<dyn Fn() + Send + Sync>,
    /// Forces a keyframe of the low track, once simulcast is on.
    low_keyframes: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Counter both tracks draw their group ids from.
    video_group_id: AtomicU64,
    /// Each track's current group at the source and its next object.
    video_groups: [Mutex<(u64, u32)>; 2],
    audio_group_id: AtomicU64,
    audio_object_id: AtomicU32,
    /// Which track each viewer gets, once simulcast is on.
    simulcast: Mutex<Option<Simulcast>>,
}

/// The track allocation of a simulcast broadcast.
struct Simulcast {
    allocator: Allocator<Uuid>,
    /// Bitrate the top track is encoded at.
    top_kbps: u32,
    low: LowState,
}

/// The low track's encoder, as the publisher knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LowState {
    Off,
    /// Started: its first keyframe makes the low track available.
    Starting,
    Running,
}

fn track_index(track: Track) -> usize {
    match track {
        Track::Top => 0,
        Track::Low => 1,
    }
}

fn track_label(track: Track) -> &'static str {
    match track {
        Track::Top => "alta",
        Track::Low => "baixa",
    }
}

/// What the viewers whose telemetry one track's bitrate controller hears
/// report (`Allocator::counts_for`).
#[derive(Debug, Default)]
pub struct TrackViewers {
    /// Viewers connected or connecting.
    pub viewers: usize,
    pub connected: usize,
    /// Connected viewers whose send queue overflowed lately.
    pub congested: usize,
    /// Fresh frame loss of each connected viewer.
    pub losses: Vec<f64>,
    /// Loss of the worst of them (`Allocator::track_loss`).
    pub loss: Option<f64>,
    /// Fresh round-trip times of the connected viewers.
    pub rtts: Vec<f64>,
}

impl Publisher {
    /// Starts a broadcast on the process's shared media endpoint. Blocks on
    /// the runtime the first time that endpoint is bound.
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
        let media = runtime()?.block_on(MediaEndpoint::shared(lan, &log))?;
        Self::start_on(
            media,
            stream_id,
            codec,
            width,
            height,
            fps,
            has_audio,
            log,
            keyframe_trigger,
        )
    }

    /// Starts a broadcast that accepts its viewers on `media`.
    pub fn start_on(
        media: Arc<MediaEndpoint>,
        stream_id: Uuid,
        codec: String,
        width: u32,
        height: u32,
        fps: u32,
        has_audio: bool,
        log: Diagnostics,
        keyframe_trigger: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>> {
        let peers: Arc<Mutex<Vec<Arc<PeerInvite>>>> = Arc::new(Mutex::new(Vec::new()));
        let publisher = Arc::new(Self {
            stream_id,
            media: media.clone(),
            log,
            codec: Mutex::new(codec),
            width: AtomicU32::new(width),
            height: AtomicU32::new(height),
            fps: AtomicU32::new(fps),
            has_audio: AtomicBool::new(has_audio),
            peers: peers.clone(),
            keyframe_trigger,
            low_keyframes: Mutex::new(None),
            video_group_id: AtomicU64::new(0),
            video_groups: Default::default(),
            audio_group_id: AtomicU64::new(0),
            audio_object_id: AtomicU32::new(0),
            simulcast: Mutex::new(None),
        });
        media.register(&publisher);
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
            remote: Mutex::new(None),
            lag: Mutex::new(None),
            tracks: Mutex::new(TrackSwitch::default()),
            offered: VideoFormat::from_name(&codec),
            stop,
        });
        let token = peer.token;
        peers.push(peer);
        Ok(MoqOffer {
            addr: self.media.addr(),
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

    /// Sends a video frame of the top track to every connected viewer on it
    /// that decodes `format`. The first frame of a format must be a keyframe.
    pub fn push_video(&self, format: VideoFormat, pts_ms: u64, keyframe: bool, payload: Vec<u8>) {
        self.push_track_video(Track::Top, format, pts_ms, keyframe, payload);
    }

    /// Sends a video frame of `track` to every connected viewer on it that
    /// decodes `format`. The low track's first keyframe after
    /// [`Self::low_starting`] makes it available to the viewers that need it.
    pub fn push_track_video(
        &self,
        track: Track,
        format: VideoFormat,
        pts_ms: u64,
        keyframe: bool,
        payload: Vec<u8>,
    ) {
        let (group_id, object_id) = {
            let mut group = self.video_groups[track_index(track)].lock().unwrap();
            if keyframe || group.0 == 0 {
                *group = (self.video_group_id.fetch_add(1, Relaxed) + 1, 1);
                (group.0, 0)
            } else {
                group.1 += 1;
                (group.0, group.1 - 1)
            }
        };
        if track == Track::Low && keyframe {
            self.low_keyframe(Instant::now());
        }
        self.send_video(MediaFrame {
            track: TRACK_VIDEO,
            rendition: track,
            format: Some(format),
            group_id,
            object_id,
            pts_ms,
            keyframe,
            payload: Arc::from(payload),
        });
    }

    /// Passes on a video frame received from another broadcast, keeping its
    /// group and object. A late frame of a group already replaced is
    /// dropped: the viewer's sender would otherwise skip the whole new GOP.
    pub fn relay_video(
        &self,
        format: VideoFormat,
        group_id: u64,
        object_id: u32,
        pts_ms: u64,
        keyframe: bool,
        payload: &[u8],
    ) {
        if group_id < self.video_group_id.fetch_max(group_id, Relaxed) {
            return;
        }
        self.send_video(MediaFrame {
            track: TRACK_VIDEO,
            rendition: Track::Top,
            format: Some(format),
            group_id,
            object_id,
            pts_ms,
            keyframe,
            payload: Arc::from(payload),
        });
    }

    /// Passes on an audio frame received from another broadcast.
    pub fn relay_audio(&self, group_id: u64, object_id: u32, pts_ms: u64, payload: &[u8]) {
        self.send_audio(MediaFrame {
            track: TRACK_AUDIO,
            rendition: Track::Top,
            format: None,
            group_id,
            object_id,
            pts_ms,
            keyframe: object_id == 0,
            payload: Arc::from(payload),
        });
    }

    /// Queues a video frame for every connected viewer that decodes it and
    /// is on its track (or moves to it at this keyframe), in the group that
    /// viewer numbers it in. Only frames queued for a viewer count as
    /// offered to it.
    fn send_video(&self, frame: MediaFrame) {
        let Some(format) = frame.format else {
            return;
        };
        let mut moved = Vec::new();
        {
            let peers = self.peers.lock().unwrap();
            for peer in peers.iter() {
                if peer.conn_state() != ConnState::Connected || !peer.decodes(format) {
                    continue;
                }
                let Some(tx) = peer.video_tx.lock().unwrap().clone() else {
                    continue;
                };
                let group_id = {
                    let mut tracks = peer.tracks.lock().unwrap();
                    let before = tracks.current();
                    let admitted = tracks.admit(frame.rendition, frame.group_id, frame.keyframe);
                    let Some(group_id) = admitted else {
                        continue;
                    };
                    if tracks.current() != before {
                        moved.push((peer.clone(), before, tracks.current()));
                    }
                    group_id
                };
                let queued = tx
                    .try_send(MediaFrame {
                        group_id,
                        ..frame.clone()
                    })
                    .is_ok();
                if let Ok(mut t) = peer.telemetry.lock() {
                    t.offered_video(frame.pts_ms);
                    if !queued {
                        t.record_local_drop();
                    }
                }
            }
        }
        for (peer, from, to) in moved {
            self.log.info(
                "moq",
                format_args!(
                    "amigo={} · trilha de vídeo: {} → {}",
                    peer.label(),
                    track_label(from),
                    track_label(to),
                ),
            );
        }
    }

    /// Turns this broadcast into a simulcast one: a viewer whose path cannot
    /// carry the top track (encoded at `top_kbps`) may move to a low track,
    /// whose forced keyframes go through `low_keyframes`.
    pub fn enable_simulcast(&self, top_kbps: u32, low_keyframes: Arc<dyn Fn() + Send + Sync>) {
        *self.low_keyframes.lock().unwrap() = Some(low_keyframes);
        let mut simulcast = self.simulcast.lock().unwrap();
        let mut allocator = Allocator::new();
        // A viewer that subscribed already and does not say what it decodes
        // can only take the top track.
        let now = Instant::now();
        for peer in self.peers.lock().unwrap().iter() {
            if peer.conn_state() == ConnState::Connected && !peer.reads_tagged_video() {
                allocator.pin_top(now, peer.id);
            }
        }
        *simulcast = Some(Simulcast {
            allocator,
            top_kbps,
            low: LowState::Off,
        });
    }

    /// The top track is now encoded at `kbps`.
    pub fn set_top_kbps(&self, kbps: u32) {
        if let Some(simulcast) = self.simulcast.lock().unwrap().as_mut() {
            simulcast.top_kbps = kbps;
        }
    }

    /// What to do with the low track's encoder now (`Off` without simulcast).
    pub fn low_encoder(&self, now: Instant) -> LowEncoder {
        self.simulcast
            .lock()
            .unwrap()
            .as_ref()
            .map_or(LowEncoder::Off, |simulcast| simulcast.allocator.low_encoder(now))
    }

    /// Bitrate to start the low encoder at (`Allocator::low_start_kbps`).
    pub fn low_start_kbps(&self) -> Option<u32> {
        self.simulcast
            .lock()
            .unwrap()
            .as_ref()
            .map(|simulcast| simulcast.allocator.low_start_kbps())
    }

    /// The low encoder is starting: its first keyframe moves the viewers
    /// that need it to the low track.
    pub fn low_starting(&self) {
        if let Some(simulcast) = self.simulcast.lock().unwrap().as_mut() {
            simulcast.low = LowState::Starting;
        }
    }

    /// The low track's encoder produced a keyframe: the first one after it
    /// started makes the track available. The viewers moving to it move at
    /// this keyframe, so none is asked for.
    fn low_keyframe(&self, now: Instant) {
        let started = match self.simulcast.lock().unwrap().as_mut() {
            Some(simulcast) if simulcast.low == LowState::Starting => {
                simulcast.allocator.low_started(now);
                simulcast.low = LowState::Running;
                true
            }
            _ => false,
        };
        if started {
            self.reconcile(Some(Track::Low));
        }
    }

    /// The low encoder is stopping: its viewers move back to the top track
    /// at its next keyframe. Keep the low encoder running until
    /// [`Self::viewers_on`] the low track is 0, or they see a gap until then.
    pub fn low_stopped(&self, now: Instant) {
        if let Some(simulcast) = self.simulcast.lock().unwrap().as_mut() {
            if simulcast.low == LowState::Running {
                simulcast.allocator.low_stopped(now);
            }
            simulcast.low = LowState::Off;
        }
        self.reconcile(None);
    }

    /// Connected viewers being sent `track` now.
    pub fn viewers_on(&self, track: Track) -> usize {
        self.peers
            .lock()
            .unwrap()
            .iter()
            .filter(|peer| {
                peer.conn_state() == ConnState::Connected
                    && peer.tracks.lock().unwrap().current() == track
            })
            .count()
    }

    /// What the viewers that count for `track`'s bitrate controller report.
    /// Without simulcast every viewer counts for the top track.
    pub fn track_viewers(&self, now: Instant, track: Track) -> TrackViewers {
        let simulcast = self.simulcast.lock().unwrap();
        let counts_for = |id: &Uuid| {
            simulcast
                .as_ref()
                .map_or(Some(Track::Top), |simulcast| simulcast.allocator.counts_for(now, id))
        };
        let mut viewers = TrackViewers::default();
        let mut losses = Vec::new();
        for peer in self.peers.lock().unwrap().iter() {
            let state = peer.conn_state();
            if !matches!(state, ConnState::Connected | ConnState::Connecting)
                || counts_for(&peer.id) != Some(track)
            {
                continue;
            }
            viewers.viewers += 1;
            if state != ConnState::Connected {
                continue;
            }
            viewers.connected += 1;
            let Ok(t) = peer.telemetry.try_lock() else {
                continue;
            };
            if t.is_locally_congested() {
                viewers.congested += 1;
            }
            let fresh = t
                .sampled_at
                .is_some_and(|time| now.saturating_duration_since(time) < Duration::from_secs(9));
            if fresh {
                if let Some(loss) = t.loss_frac {
                    losses.push((peer.id, loss));
                }
                if let Some(rtt) = t.rtt_ms {
                    viewers.rtts.push(rtt);
                }
            }
        }
        viewers.losses = losses.iter().map(|&(_, loss)| loss).collect();
        viewers.loss = match simulcast.as_ref() {
            Some(simulcast) => simulcast.allocator.track_loss(
                now,
                track,
                losses.iter().map(|(id, loss)| (id, *loss)),
            ),
            None => broadcast_loss(viewers.losses.iter().copied()),
        };
        viewers
    }

    /// A viewer's telemetry, for the allocator.
    fn report_viewer(&self, now: Instant, peer: &PeerInvite, report: ViewerReport) {
        {
            let mut simulcast = self.simulcast.lock().unwrap();
            let Some(simulcast) = simulcast.as_mut() else {
                return;
            };
            let top_kbps = simulcast.top_kbps;
            simulcast.allocator.report(now, peer.id, report, top_kbps);
        }
        self.reconcile(None);
    }

    /// Points every viewer at the track the allocator gives it, and asks
    /// each track a viewer is moving to for a keyframe, unless one of
    /// `keyframe_of` is about to go out.
    fn reconcile(&self, keyframe_of: Option<Track>) {
        let mut wanted = [false; 2];
        {
            let simulcast = self.simulcast.lock().unwrap();
            let Some(simulcast) = simulcast.as_ref() else {
                return;
            };
            for peer in self.peers.lock().unwrap().iter() {
                if peer.conn_state() != ConnState::Connected {
                    continue;
                }
                let track = simulcast.allocator.track(&peer.id);
                let mut tracks = peer.tracks.lock().unwrap();
                if tracks.want(track) && tracks.current() != track && keyframe_of != Some(track) {
                    wanted[track_index(track)] = true;
                }
            }
        }
        for track in [Track::Top, Track::Low] {
            if wanted[track_index(track)] {
                self.request_keyframe(track);
            }
        }
    }

    /// Asks `track`'s encoder for a keyframe, through its pacer.
    fn request_keyframe(&self, track: Track) {
        let trigger = match track {
            Track::Top => Some(self.keyframe_trigger.clone()),
            Track::Low => self.low_keyframes.lock().unwrap().clone(),
        };
        if let Some(trigger) = trigger {
            trigger();
        }
    }

    /// Keyframe requests on behalf of `peer` (it joined, lost data or its
    /// send queue overflowed): they go to the track it is moving to, or the
    /// one it is on.
    fn keyframes_for(self: &Arc<Self>, peer: &Arc<PeerInvite>) -> Arc<dyn Fn() + Send + Sync> {
        let (publisher, peer) = (Arc::downgrade(self), Arc::downgrade(peer));
        Arc::new(move || {
            if let (Some(publisher), Some(peer)) = (publisher.upgrade(), peer.upgrade()) {
                let track = peer.tracks.lock().unwrap().wanted();
                publisher.request_keyframe(track);
            }
        })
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
            rendition: Track::Top,
            format: None,
            group_id,
            object_id,
            pts_ms,
            keyframe: object_id == 0,
            payload: Arc::from(payload),
        };
        self.send_audio(frame);
    }

    /// Queues an audio frame for every connected viewer.
    fn send_audio(&self, frame: MediaFrame) {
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

    /// Serves one viewer whose `Subscribe` the media endpoint already read.
    async fn serve(
        self: Arc<Self>,
        conn: Connection,
        mut ctrl_send: iroh::endpoint::SendStream,
        mut ctrl_recv: iroh::endpoint::RecvStream,
        subscribe: ControlMsg,
        log: Diagnostics,
    ) -> Result<()> {
        let ControlMsg::Subscribe {
            stream_id,
            token,
            nick,
            decoders,
        } = subscribe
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
        *peer.remote.lock().unwrap() = Some(conn.remote_id());
        *peer.decoders.lock().unwrap() = decoders.map(|names| {
            names
                .iter()
                .filter_map(|name| VideoFormat::from_name(name))
                .collect()
        });
        *peer.lag.lock().unwrap() = peer.reads_tagged_video().then(LagCap::new);
        if !peer.reads_tagged_video()
            && let Some(simulcast) = self.simulcast.lock().unwrap().as_mut()
        {
            // An older version can only take the top track.
            simulcast.allocator.pin_top(Instant::now(), peer.id);
        }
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
        // Keyframe requests for this viewer go to the track it is on.
        let kf_ctrl = self.keyframes_for(&peer);
        (kf_ctrl)();

        let mut stop_rx = peer.stop.subscribe();
        let conn_v = conn.clone();
        let peer_v = peer.clone();
        let kf_trigger = kf_ctrl.clone();
        let mut stop_v = peer.stop.subscribe();
        let video_task = tokio::spawn(async move {
            Self::run_video_sender(conn_v, vrx, peer_v, kf_trigger, &mut stop_v).await;
        });

        let conn_a = conn.clone();
        let mut stop_a = peer.stop.subscribe();
        let audio_task = tokio::spawn(async move {
            Self::run_audio_sender(conn_a, arx, &mut stop_a).await;
        });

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
                            decoders,
                        }) => {
                            let decoders: Vec<VideoFormat> = decoders
                                .unwrap_or_default()
                                .iter()
                                .filter_map(|name| VideoFormat::from_name(name))
                                .collect();
                            if !decoders.is_empty() {
                                *peer.decoders.lock().unwrap() = Some(decoders);
                            }
                            if (request_keyframe || buffer_ms > BUFFER_KEYFRAME_THRESHOLD_MS)
                                && last_kf_ctrl.elapsed() >= Duration::from_millis(300)
                            {
                                last_kf_ctrl = Instant::now();
                                (kf_ctrl)();
                            }
                            let rtt_ms = selected_path_rtt_ms(&conn);
                            let mut frame_loss = None;
                            let mut report = None;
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
                                // The congestion window says little while the
                                // track is app-limited (it stays near what the
                                // low track uses), so the allocator gets no
                                // capacity estimate and probes the top track
                                // with its backoff instead.
                                report = Some(ViewerReport {
                                    route: selected_route(&conn),
                                    loss: t.loss_frac,
                                    delivered_kbps: t.kbps,
                                    capacity_kbps: None,
                                });
                            }
                            if let Some(report) = report {
                                self.report_viewer(Instant::now(), &peer, report);
                            }
                            let rtt = rtt_ms.map(|ms| Duration::from_secs_f64(ms / 1000.0));
                            let lag_change = peer
                                .lag
                                .lock()
                                .unwrap()
                                .as_mut()
                                .and_then(|lag| lag.report(Instant::now(), newest_pts_ms, rtt));
                            match lag_change {
                                Some(LagChange::Engaged { excess, allowance_kbps }) => log.info(
                                    "moq",
                                    format_args!(
                                        "amigo={} · limite de atraso ativado: fila de {} ms além do atraso da rota · vídeo limitado a {allowance_kbps} kb/s",
                                        peer.label(),
                                        excess.as_millis(),
                                    ),
                                ),
                                Some(LagChange::Released) => log.info(
                                    "moq",
                                    format_args!(
                                        "amigo={} · limite de atraso desativado: a rota dá conta da transmissão inteira",
                                        peer.label(),
                                    ),
                                ),
                                None => {}
                            }
                            if let Some(report) = route_log.observe(Instant::now(), selected_route(&conn)) {
                                let capped = peer
                                    .capped_kbps()
                                    .map_or_else(String::new, |kbps| format!(" · vídeo limitado a {kbps} kb/s"));
                                log.info(
                                    "moq",
                                    format_args!(
                                        "amigo={} · {} · perda de quadros={} · fps decodificado={decoded_fps}{capped}",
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
        if let Some(simulcast) = self.simulcast.lock().unwrap().as_mut() {
            simulcast.allocator.leave(Instant::now(), &peer.id);
        }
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
        type Group = (u64, iroh::endpoint::SendStream);
        /// Resets a group's stream: what the viewer has not received of it is lost.
        fn reset(peer: &PeerInvite, group: Option<Group>) {
            if let Some((group_id, mut stream)) = group {
                let _ = stream.reset(1u32.into());
                peer.abandoned_video(group_id);
            }
        }

        let mut current: Option<Group> = None;
        let mut prev_stream: Option<Group> = None;
        let mut skip_until_keyframe = true;
        // Whether the lag cap ended the current group early (its stream is finished).
        let mut cut_short = false;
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
                reset(&peer, prev_stream.take());
                reset(&peer, current.take());
                skip_until_keyframe = true;
                (kf_trigger)();
                continue;
            }
            if !peer.admits_video(&frame) {
                // The viewer trails too far behind: the rest of this GOP (or
                // the whole GOP, from its keyframe) stays here. What already
                // went out of the current group still arrives, ended cleanly.
                if !cut_short && let Some((_, stream)) = current.as_mut() {
                    let _ = stream.finish();
                    cut_short = true;
                }
                continue;
            }
            if frame.keyframe {
                skip_until_keyframe = false;
                cut_short = false;
                reset(&peer, prev_stream.take());
                if let Some((group_id, mut prev)) = current.take() {
                    let _ = prev.finish();
                    prev_stream = Some((group_id, prev));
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
                            peer.abandoned_video(frame.group_id);
                            skip_until_keyframe = true;
                            continue;
                        }
                    }
                    Ok(Err(_)) => break,
                    Err(_) => {
                        // No stream credit: the viewer's backlog is not draining.
                        // Drop this GOP like a write timeout instead of blocking
                        // every later frame behind it.
                        peer.abandoned_video(frame.group_id);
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
                peer.abandoned_video(frame.group_id);
                skip_until_keyframe = true;
                continue;
            };
            if *group_id != frame.group_id || cut_short {
                peer.abandoned_video(frame.group_id);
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
                reset(&peer, prev_stream.take());
                reset(&peer, current.take());
                if let Ok(mut t) = peer.telemetry.try_lock() {
                    t.lost_groups_local += 1;
                }
                skip_until_keyframe = true;
                (kf_trigger)();
            }
        }
        if let Some((_, mut older)) = prev_stream.take() {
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

impl Publisher {
    /// Ends the broadcast: no new viewer is accepted and every viewer's
    /// connection is closed by its own `serve` task. The endpoint stays.
    fn close(&self) {
        self.media.unregister(self.stream_id);
        if let Ok(peers) = self.peers.lock() {
            for peer in peers.iter() {
                let _ = peer.stop.send(true);
            }
        }
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        self.close();
    }
}

/// A broadcast passing a subscription on to friends. Its viewers' `serve`
/// tasks hold the publisher, so dropping the last handle closes it.
pub struct Relay(Arc<Publisher>);

impl std::ops::Deref for Relay {
    type Target = Publisher;

    fn deref(&self) -> &Publisher {
        &self.0
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.0.close();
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
    /// What the broadcast was offered as, for a relay of it.
    source: Source,
    /// The video formats this viewer decodes.
    decodes: Vec<VideoFormat>,
    /// The broadcast passing this subscription on to friends, while any
    /// handle to it lives.
    relay: Mutex<Weak<Relay>>,
    stop: watch::Sender<bool>,
}

/// What a broadcast was offered as.
struct Source {
    codec: String,
    width: u32,
    height: u32,
    fps: u32,
    has_audio: bool,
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

    /// Passes this subscription's media on to the viewers of a new
    /// broadcast on `media`: a friend forwarding to a friend that cannot
    /// reach the broadcaster directly. Frames keep their groups and
    /// objects, and the relay's keyframe requests go upstream, where the
    /// broadcaster's pacer decides. Every viewer it is asked for shares one
    /// relay; forwarding ends when the last handle to it is dropped.
    pub fn forward(self: &Arc<Self>, media: Arc<MediaEndpoint>, log: Diagnostics) -> Result<Arc<Relay>> {
        let mut relay = self.relay.lock().unwrap();
        if let Some(relay) = relay.upgrade() {
            return Ok(relay);
        }
        let upstream = Arc::downgrade(self);
        let source = &self.source;
        let publisher = Publisher::start_on(
            media,
            Uuid::new_v4(),
            source.codec.clone(),
            source.width,
            source.height,
            source.fps,
            source.has_audio,
            log,
            Arc::new(move || {
                if let Some(upstream) = upstream.upgrade() {
                    upstream.request_keyframe();
                }
            }),
        )?;
        let handle = Arc::new(Relay(publisher));
        *relay = Arc::downgrade(&handle);
        Ok(handle)
    }

    /// What this viewer and every friend it forwards to decode, for the
    /// broadcaster's choice of codec. A friend that shares no format with
    /// it does not narrow it: that friend cannot be served anyway.
    fn upstream_decoders(&self) -> Vec<VideoFormat> {
        let mut formats = self.decodes.clone();
        let Some(relay) = self.relay() else {
            return formats;
        };
        for peer in relay.peers_snapshot() {
            if peer.conn_state() != ConnState::Connected {
                continue;
            }
            let theirs = peer.decodable();
            let common: Vec<_> = formats
                .iter()
                .copied()
                .filter(|format| theirs.contains(format))
                .collect();
            if !common.is_empty() {
                formats = common;
            }
        }
        formats
    }

    fn relay(&self) -> Option<Arc<Relay>> {
        self.relay.lock().unwrap().upgrade()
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

/// The media endpoint a subscription dials from.
enum MediaSource {
    /// The process's shared endpoint for LAN (`true`) or Internet.
    Shared(bool),
    Given(Arc<MediaEndpoint>),
}

/// Watches `offer` from the process's shared media endpoint.
pub fn spawn_subscriber(
    offer: MoqOffer,
    lan: bool,
    nick: String,
    log: Diagnostics,
    network: metrics::SharedNetwork,
    decodes: Vec<VideoFormat>,
    callbacks: SubscriberCallbacks,
) -> Result<Arc<SubscriberState>> {
    start_subscriber(MediaSource::Shared(lan), offer, nick, log, network, decodes, callbacks)
}

/// Watches `offer` from `media`.
pub fn spawn_subscriber_via(
    media: Arc<MediaEndpoint>,
    offer: MoqOffer,
    nick: String,
    log: Diagnostics,
    network: metrics::SharedNetwork,
    decodes: Vec<VideoFormat>,
    callbacks: SubscriberCallbacks,
) -> Result<Arc<SubscriberState>> {
    start_subscriber(MediaSource::Given(media), offer, nick, log, network, decodes, callbacks)
}

fn start_subscriber(
    source: MediaSource,
    offer: MoqOffer,
    nick: String,
    log: Diagnostics,
    network: metrics::SharedNetwork,
    decodes: Vec<VideoFormat>,
    callbacks: SubscriberCallbacks,
) -> Result<Arc<SubscriberState>> {
    let lan = match &source {
        MediaSource::Shared(lan) => *lan,
        MediaSource::Given(media) => media.lan(),
    };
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
        source: Source {
            codec: offer.codec.clone(),
            width: offer.width,
            height: offer.height,
            fps: offer.fps,
            has_audio: offer.has_audio,
        },
        relay: Mutex::new(Weak::new()),
        decodes: decodes.clone(),
        stop,
    });

    let sub = state.clone();
    let id = offer.stream_id.simple().to_string()[..8].to_owned();
    // The format of `TRACK_VIDEO`, all an older publisher sends.
    let legacy_format = VideoFormat::from_name(&offer.codec);
    handle.spawn(async move {
        let media = match source {
            MediaSource::Shared(lan) => MediaEndpoint::shared(lan, &log).await,
            MediaSource::Given(media) => Ok(media),
        };
        // iroh cannot dial its own endpoint, so a broadcast of this same
        // process is watched from a private endpoint, closed with the
        // subscription. Any other is dialed from the shared one, which stays.
        let private = match &media {
            Ok(media) if media.id() != offer.addr.id => Ok(None),
            _ => bind_endpoint(lan, false).await.map(Some),
        };
        let (endpoint, private, shared) = match (media, private) {
            (Ok(media), Ok(None)) => (media.endpoint.clone(), None, Some(media)),
            (_, Ok(Some(own))) => (own.clone(), Some(own), None),
            (_, Err(err)) | (Err(err), _) => {
                *sub.error.lock().unwrap() = Some(format!("{err:#}"));
                sub.state.store(ConnState::Failed as u8, Relaxed);
                return;
            }
        };
        let close_private = || async {
            if let Some(own) = &private {
                own.close().await;
            }
        };
        let conn = match timeout(Duration::from_secs(20), endpoint.connect(offer.addr.clone(), ALPN)).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                *sub.error.lock().unwrap() = Some(format!("Falha ao conectar via MoQ/Iroh: {err:#}"));
                sub.state.store(ConnState::Failed as u8, Relaxed);
                close_private().await;
                return;
            }
            Err(_) => {
                *sub.error.lock().unwrap() = Some("Tempo limite ao conectar na transmissão via MoQ.".into());
                sub.state.store(ConnState::Failed as u8, Relaxed);
                close_private().await;
                return;
            }
        };
        if let Some(shared) = &shared {
            shared.track(&conn);
        }

        let Ok((mut ctrl_send, mut ctrl_recv)) = conn.open_bi().await else {
            *sub.error.lock().unwrap() = Some("Falha ao abrir canal de controle MoQ.".into());
            sub.state.store(ConnState::Failed as u8, Relaxed);
            conn.close(0u32.into(), b"failed");
            close_private().await;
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
            conn.close(0u32.into(), b"failed");
            close_private().await;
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
                conn.close(0u32.into(), b"failed");
                close_private().await;
                return;
            }
            _ => {
                *sub.error.lock().unwrap() = Some("Transmissor não respondeu ao handshake MoQ.".into());
                sub.state.store(ConnState::Failed as u8, Relaxed);
                conn.close(0u32.into(), b"failed");
                close_private().await;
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
                        decoders: Some(
                            sub.upstream_decoders()
                                .iter()
                                .map(|format| format.name().to_owned())
                                .collect(),
                        ),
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
                            while let Ok(Some((object_id, pts_ms, keyframe, payload))) = read_object(&mut recv).await {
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
                                if let Some(relay) = sub_c.relay() {
                                    relay.relay_video(format, group_id, object_id, pts_ms, keyframe, &payload);
                                }
                                (cb_v)(format, pts_ms, keyframe, payload);
                            }
                            if !received_any && latest_vg.load(Relaxed) > group_id + 1 {
                                sub_c.dropped_groups.fetch_add(1, Relaxed);
                                sub_c.request_keyframe();
                            }
                        } else if track == TRACK_AUDIO {
                            while let Ok(Some((object_id, pts_ms, _, payload))) = read_object(&mut recv).await {
                                sub_c.acked_bytes.fetch_add(payload.len() as u64, Relaxed);
                                if let Some(relay) = sub_c.relay() {
                                    relay.relay_audio(group_id, object_id, pts_ms, &payload);
                                }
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
        close_private().await;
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
            remote: Mutex::new(None),
            lag: Mutex::new(None),
            tracks: Mutex::new(TrackSwitch::default()),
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
                    rendition: Track::Top,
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
                    rendition: Track::Top,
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

    /// Counts the video frames a subscription delivers.
    fn counting(frames: &Arc<AtomicU64>) -> SubscriberCallbacks {
        let frames = frames.clone();
        SubscriberCallbacks {
            on_video: Arc::new(move |_, _, _, _| {
                frames.fetch_add(1, Relaxed);
            }),
            on_audio: Arc::new(|_, _| {}),
        }
    }

    /// Waits until `done` holds, or fails with `what` after `secs`.
    async fn eventually(secs: u64, what: &str, done: impl Fn() -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !done() {
            ensure!(Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }

    /// Bia broadcasts; Caio watches her and forwards to Gabi, who cannot
    /// reach Bia: Gabi gets Bia's frames, keyframe first, her keyframe
    /// requests reach Bia, and dropping Caio's forwarding ends hers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_friend_forwards_a_broadcast_to_a_friend_and_keyframe_requests_go_upstream() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-forward-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let bind = || MediaEndpoint::bind(true, MediaPorts::default(), log.clone());
        let (bia, caio, gabi) = (bind().await?, bind().await?, bind().await?);
        let requests = Arc::new(AtomicU64::new(0));
        let counted = requests.clone();
        let publisher = Publisher::start_on(
            bia.clone(),
            Uuid::new_v4(),
            "H264".into(),
            1280,
            720,
            60,
            true,
            log.clone(),
            Arc::new(move || {
                counted.fetch_add(1, Relaxed);
            }),
        )?;
        let caio_frames = Arc::new(AtomicU64::new(0));
        let watching = spawn_subscriber_via(
            caio.clone(),
            publisher.create_invite(4)?,
            "Caio".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H264],
            counting(&caio_frames),
        )?;
        eventually(10, "Caio did not connect to Bia", || {
            watching.conn_state() == ConnState::Connected
        })
        .await?;
        let before = requests.load(Relaxed);

        let relay = watching.forward(caio.clone(), log.clone())?;
        assert!(Arc::ptr_eq(&relay, &watching.forward(caio.clone(), log.clone())?));
        let offer = relay.create_invite(4)?;
        assert_eq!((offer.codec.as_str(), offer.width, offer.fps), ("H264", 1280, 60));
        assert!(offer.has_audio);
        let video: Arc<Mutex<Vec<(u64, bool)>>> = Default::default();
        let audio = Arc::new(AtomicU64::new(0));
        let (got_video, got_audio) = (video.clone(), audio.clone());
        let forwarded = spawn_subscriber_via(
            gabi.clone(),
            offer,
            "Gabi".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H264],
            SubscriberCallbacks {
                on_video: Arc::new(move |_, pts_ms, keyframe, _| {
                    got_video.lock().unwrap().push((pts_ms, keyframe));
                }),
                on_audio: Arc::new(move |_, _| {
                    got_audio.fetch_add(1, Relaxed);
                }),
            },
        )?;
        eventually(10, "Gabi did not connect to Caio", || {
            forwarded.conn_state() == ConnState::Connected
        })
        .await?;
        eventually(3, "Gabi's keyframe request did not reach Bia", || {
            requests.load(Relaxed) > before
        })
        .await?;

        let t0 = Instant::now();
        let total = 3 * 60;
        for i in 0..total {
            let keyframe = i % 60 == 0;
            let size = if keyframe { 40 * 1024 } else { 4 * 1024 };
            publisher.push_video(VideoFormat::H264, i * 1000 / 60, keyframe, vec![7; size]);
            if i % 3 == 0 {
                publisher.push_audio(i * 1000 / 60, vec![1; 160]);
            }
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                t0 + Duration::from_micros((i + 1) * 16_666),
            ))
            .await;
        }
        eventually(5, "Gabi got too few forwarded frames", || {
            video.lock().unwrap().len() as u64 >= total * 9 / 10
        })
        .await?;
        let frames = video.lock().unwrap().clone();
        assert!(frames[0].1, "the first forwarded frame is not a keyframe");
        assert!(frames.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(audio.load(Relaxed) > 0, "no forwarded audio");
        assert!(caio_frames.load(Relaxed) >= total * 9 / 10);

        drop(relay);
        eventually(5, "Gabi's forwarding outlived Caio's relay", || {
            forwarded.conn_state() != ConnState::Connected
        })
        .await?;
        assert_eq!(watching.conn_state(), ConnState::Connected);
        watching.stop();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    /// The broadcaster picks a codec its viewers decode, but it sees only
    /// the friend that forwards, not the friends behind it. The friend
    /// reports what it and every friend it forwards to decode, and stops
    /// narrowing when it stops forwarding.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_forwarding_friend_tells_the_broadcaster_what_its_viewers_decode() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-forward-codec-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let bind = || MediaEndpoint::bind(true, MediaPorts::default(), log.clone());
        let (bia, caio, gabi) = (bind().await?, bind().await?, bind().await?);
        let publisher = Publisher::start_on(
            bia.clone(),
            Uuid::new_v4(),
            "H264".into(),
            1280,
            720,
            60,
            false,
            log.clone(),
            Arc::new(|| {}),
        )?;
        let frames = Arc::new(AtomicU64::new(0));
        let watching = spawn_subscriber_via(
            caio.clone(),
            publisher.create_invite(4)?,
            "Caio".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H265, VideoFormat::H264],
            counting(&frames),
        )?;
        eventually(10, "Caio did not connect to Bia", || {
            watching.conn_state() == ConnState::Connected
        })
        .await?;
        let caio_at_bia = publisher.peers_snapshot()[0].clone();
        let decodes = || caio_at_bia.decodable();
        assert_eq!(decodes(), vec![VideoFormat::H265, VideoFormat::H264]);

        let relay = watching.forward(caio.clone(), log.clone())?;
        let forwarded = spawn_subscriber_via(
            gabi.clone(),
            relay.create_invite(4)?,
            "Gabi".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H264, VideoFormat::Vp8],
            counting(&frames),
        )?;
        eventually(10, "Gabi did not connect to Caio", || {
            forwarded.conn_state() == ConnState::Connected
        })
        .await?;
        eventually(4, "Bia still thinks Caio's viewers decode H.265", || {
            decodes() == vec![VideoFormat::H264]
        })
        .await?;

        drop(relay);
        eventually(4, "Bia still narrows Caio after he stopped forwarding", || {
            decodes() == vec![VideoFormat::H265, VideoFormat::H264]
        })
        .await?;
        watching.stop();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[test]
    fn congestion_control_stays_cubic_unless_bbr3_is_asked_for() {
        assert_eq!(Congestion::parse(None), Congestion::Cubic);
        assert_eq!(Congestion::parse(Some("")), Congestion::Cubic);
        assert_eq!(Congestion::parse(Some("reno")), Congestion::Cubic);
        assert_eq!(Congestion::parse(Some("bbr3")), Congestion::Bbr3);
        assert_eq!(Congestion::parse(Some(" BBR ")), Congestion::Bbr3);
    }

    /// noq's BBR3 once panicked on an integer overflow: frames must keep
    /// flowing on BBR3 connections. `JANJINHA_BBR3_SECS` makes it a soak.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn video_flows_over_bbr3_connections() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-bbr3-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let secs: u64 = std::env::var("JANJINHA_BBR3_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        let bind = || {
            MediaEndpoint::bind_with(true, MediaPorts::default(), Congestion::Bbr3, log.clone())
        };
        let (host, viewer) = (bind().await?, bind().await?);
        let publisher = Publisher::start_on(
            host.clone(),
            Uuid::new_v4(),
            "H264".into(),
            1280,
            720,
            60,
            false,
            log.clone(),
            Arc::new(|| {}),
        )?;
        let frames = Arc::new(AtomicU64::new(0));
        let sub = spawn_subscriber_via(
            viewer.clone(),
            publisher.create_invite(4)?,
            "Amigo".into(),
            log.clone(),
            Default::default(),
            vec![VideoFormat::H264],
            counting(&frames),
        )?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while sub.conn_state() != ConnState::Connected {
            ensure!(Instant::now() < deadline, "the viewer did not connect");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        for conn in host.connections().iter().chain(&viewer.connections()) {
            let controller = conn.congestion_state(PathId::ZERO).context("no controller")?;
            ensure!(
                controller.into_any().downcast::<noq_proto::congestion::Bbr3>().is_ok(),
                "the connection does not run BBR3"
            );
        }

        let total = secs * 60;
        let t0 = Instant::now();
        for i in 0..total {
            let keyframe = i % 60 == 0;
            let size = if keyframe { 60 * 1024 } else { 6 * 1024 };
            publisher.push_video(VideoFormat::H264, i * 1000 / 60, keyframe, vec![7; size]);
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                t0 + Duration::from_micros((i + 1) * 16_666),
            ))
            .await;
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while frames.load(Relaxed) < total * 95 / 100 {
            ensure!(
                Instant::now() < deadline,
                "only {} of {total} frames arrived over BBR3",
                frames.load(Relaxed)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        sub.stop();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn each_side_reports_one_path_per_friend_while_connected() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-paths-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let host = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let viewer = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let start = || {
            Publisher::start_on(
                host.clone(),
                Uuid::new_v4(),
                "H264".into(),
                1280,
                720,
                60,
                false,
                log.clone(),
                Arc::new(|| {}),
            )
        };
        let (screen, webcam) = (start()?, start()?);
        let frames = Arc::new(AtomicU64::new(0));
        let subs = [&screen, &webcam]
            .map(|publisher| {
                spawn_subscriber_via(
                    viewer.clone(),
                    publisher.create_invite(4)?,
                    "Amigo".into(),
                    log.clone(),
                    Default::default(),
                    vec![VideoFormat::H264],
                    counting(&frames),
                )
            })
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while subs
            .iter()
            .any(|sub| sub.conn_state() != ConnState::Connected)
        {
            ensure!(Instant::now() < deadline, "the viewer did not connect");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Two subscriptions, one friend: each side sees a single direct path.
        let seen_by_host = host.paths();
        let seen_by_viewer = viewer.paths();
        assert_eq!(seen_by_host.len(), 1, "{seen_by_host:?}");
        assert_eq!(seen_by_host[0].remote, viewer.id());
        assert_eq!(seen_by_host[0].route, Route::Direct);
        assert_eq!(seen_by_viewer.len(), 1, "{seen_by_viewer:?}");
        assert_eq!(seen_by_viewer[0].remote, host.id());

        for sub in &subs {
            sub.stop();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while !host.paths().is_empty() || !viewer.paths().is_empty() {
            ensure!(Instant::now() < deadline, "closed connections still listed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop((screen, webcam));
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_path_probe_shows_the_route_on_both_ends_until_it_is_dropped() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-probe-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        let me = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let friend = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;

        // Neither broadcasts nor watches: the probe alone gives the route.
        let probe = me.probe(friend.addr()).await?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while me.paths().is_empty() || friend.paths().is_empty() {
            ensure!(Instant::now() < deadline, "the probe's path is not listed");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (mine, theirs) = (me.paths(), friend.paths());
        assert_eq!(mine.len(), 1, "{mine:?}");
        assert_eq!(mine[0].remote, friend.id());
        assert_eq!(mine[0].route, Route::Direct);
        assert_eq!(theirs.len(), 1, "{theirs:?}");
        assert_eq!(theirs[0].remote, me.id());

        // The friend keeps it open: it is not a viewer waiting to subscribe.
        tokio::time::sleep(Duration::from_secs(11)).await;
        assert_eq!(friend.paths().len(), 1, "the friend dropped an idle probe");
        assert!(probe.held() >= Duration::from_secs(11));

        drop(probe);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !me.paths().is_empty() || !friend.paths().is_empty() {
            ensure!(Instant::now() < deadline, "a dropped probe is still listed");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let lines = log.view().recent;
        assert!(
            !lines.iter().any(|line| line.contains("Conexão MoQ encerrada")),
            "a probe was logged as a failed MoQ connection: {lines:#?}"
        );
        me.close().await;
        friend.close().await;
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    /// A probe dialed with nothing but the friend's id and relay, as room
    /// members announce themselves, through iroh's real relays:
    /// `cargo test --locked live_path_probe -- --ignored --nocapture`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "needs the Internet"]
    async fn live_path_probe_by_relay_alone() -> Result<()> {
        let log = Diagnostics::default();
        let me = MediaEndpoint::bind(false, MediaPorts::default(), log.clone()).await?;
        let friend = MediaEndpoint::bind(false, MediaPorts::default(), log.clone()).await?;
        let deadline = Instant::now() + Duration::from_secs(15);
        let relay = loop {
            if let Some(relay) = friend.relay_url() {
                break relay;
            }
            ensure!(Instant::now() < deadline, "no home relay in 15 s");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        let started = Instant::now();
        let probe = me
            .probe(EndpointAddr::new(friend.id()).with_relay_url(relay))
            .await?;
        println!("probe open after {:?}", started.elapsed());
        let deadline = Instant::now() + Duration::from_secs(15);
        while me.paths().first().is_none_or(|path| path.route != Route::Direct) {
            ensure!(Instant::now() < deadline, "no direct path: {:?}", me.paths());
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        println!("direct after {:?}: {:?}", started.elapsed(), me.paths());
        drop(probe);
        me.close().await;
        friend.close().await;
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn broadcasts_share_one_media_endpoint_and_viewers_dial_from_theirs() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-shared-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let host = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let viewer = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let start = |media: &Arc<MediaEndpoint>| {
            Publisher::start_on(
                media.clone(),
                Uuid::new_v4(),
                "H264".into(),
                1280,
                720,
                60,
                false,
                log.clone(),
                Arc::new(|| {}),
            )
        };
        let screen = start(&host)?;
        let webcam = start(&host)?;
        let screen_offer = screen.create_invite(4)?;
        let webcam_offer = webcam.create_invite(4)?;
        // Both broadcasts answer on the host's one media endpoint.
        assert_eq!(screen_offer.addr.id, host.id());
        assert_eq!(webcam_offer.addr.id, host.id());

        let screen_frames = Arc::new(AtomicU64::new(0));
        let webcam_frames = Arc::new(AtomicU64::new(0));
        let watch = |offer: MoqOffer, frames: &Arc<AtomicU64>| {
            spawn_subscriber_via(
                viewer.clone(),
                offer,
                "Amigo".into(),
                log.clone(),
                Default::default(),
                vec![VideoFormat::H264],
                counting(frames),
            )
        };
        let screen_sub = watch(screen_offer, &screen_frames)?;
        let webcam_sub = watch(webcam_offer, &webcam_frames)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while screen_sub.conn_state() != ConnState::Connected
            || webcam_sub.conn_state() != ConnState::Connected
        {
            ensure!(Instant::now() < deadline, "the viewer did not reach both broadcasts");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Each broadcast sees the viewer dial from the viewer's media endpoint.
        for publisher in [&screen, &webcam] {
            assert_eq!(publisher.peers_snapshot()[0].remote_id(), Some(viewer.id()));
        }

        for i in 0..10u64 {
            screen.push_video(VideoFormat::H264, i * 16, i == 0, vec![1; 1024]);
            webcam.push_video(VideoFormat::H264, i * 16, i == 0, vec![2; 1024]);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while screen_frames.load(Relaxed) < 10 || webcam_frames.load(Relaxed) < 10 {
            ensure!(
                Instant::now() < deadline,
                "frames did not arrive: screen={} webcam={}",
                screen_frames.load(Relaxed),
                webcam_frames.load(Relaxed),
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        screen_sub.stop();
        webcam_sub.stop();
        drop((screen, webcam));
        host.close().await;
        viewer.close().await;
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_media_endpoint_reopens_on_its_saved_port() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-ports-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        let first = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let saved = first.ports();
        ensure!(saved.ipv4.is_some(), "no IPv4 port to save");
        first.close().await;
        drop(first);

        let again = MediaEndpoint::bind(true, saved, log.clone()).await?;
        assert_eq!(again.ports().ipv4, saved.ipv4);
        again.close().await;
        let _ = std::fs::remove_dir_all(&temp_dir);
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_media_endpoint_moves_when_its_saved_port_is_taken() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-taken-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        let occupied = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))?;
        let taken = occupied.local_addr()?.port();

        let media = MediaEndpoint::bind(
            true,
            MediaPorts {
                ipv4: Some(taken),
                ipv6: None,
            },
            log.clone(),
        )
        .await?;
        let moved = media.ports().ipv4;
        media.close().await;
        drop(occupied);
        let _ = std::fs::remove_dir_all(&temp_dir);
        assert!(moved.is_some_and(|port| port != taken), "bound {moved:?}, taken {taken}");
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
            decoders: Some(vec!["H264".into()]),
        })?;
        assert!(matches!(
            serde_json::from_str::<OlderControlMsg>(&newer_viewer)?,
            OlderControlMsg::Telemetry { .. }
        ));
        Ok(())
    }

    /// A video frame the viewer got: when, its pts and whether it is a keyframe.
    type Arrival = (Instant, u64, bool);

    /// Subscribes to `offer` as a current viewer that gets video at once but
    /// reports each frame only `delay_ms` after it arrived: what the
    /// publisher sees of a viewer behind a queue that long.
    async fn watch_with_delayed_reports(
        offer: MoqOffer,
        delay_ms: Arc<AtomicU64>,
        arrivals: Arc<Mutex<Vec<Arrival>>>,
    ) -> Result<()> {
        let endpoint = bind_endpoint(true, false).await?;
        let conn = endpoint.connect(offer.addr.clone(), ALPN).await?;
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let subscribe = ControlMsg::Subscribe {
            stream_id: offer.stream_id,
            token: offer.token,
            nick: "Atrasado".into(),
            decoders: Some(vec![VideoFormat::H264.name().into()]),
        };
        write_control(&mut ctrl_send, &subscribe).await?;
        ensure!(matches!(
            read_control(&mut ctrl_recv).await?,
            ControlMsg::SubscribeOk { .. }
        ));
        let reader = tokio::spawn({
            let (conn, arrivals) = (conn.clone(), arrivals.clone());
            async move {
                while let Ok(mut recv) = conn.accept_uni().await {
                    let arrivals = arrivals.clone();
                    tokio::spawn(async move {
                        let mut header = [0u8; 10];
                        if recv.read_exact(&mut header).await.is_err()
                            || header[0] != TRACK_VIDEO_TAGGED
                        {
                            return;
                        }
                        while let Ok(Some((_, pts_ms, keyframe, _))) = read_object(&mut recv).await
                        {
                            arrivals
                                .lock()
                                .unwrap()
                                .push((Instant::now(), pts_ms, keyframe));
                        }
                    });
                }
            }
        });
        loop {
            let delay = Duration::from_millis(delay_ms.load(Relaxed));
            let (newest, frames, bytes) = Instant::now()
                .checked_sub(delay)
                .map(|until| {
                    let arrivals = arrivals.lock().unwrap();
                    let reported = arrivals.iter().filter(|(at, ..)| *at <= until);
                    let newest = reported.clone().map(|(_, pts, _)| *pts).max();
                    let frames = reported.count() as u64;
                    (newest, frames, frames * 1_000)
                })
                .unwrap_or_default();
            let telemetry = ControlMsg::Telemetry {
                decoded_fps: 60,
                buffer_ms: 50,
                acked_bytes: bytes,
                acked_frames: frames,
                dropped_groups: 0,
                request_keyframe: false,
                newest_pts_ms: newest,
                decoders: None,
            };
            if write_control(&mut ctrl_send, &telemetry).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        reader.abort();
        Ok(())
    }

    /// A video frame a viewer got: its group, whether it is a keyframe, and
    /// its payload.
    type Seen = (u64, bool, Vec<u8>);

    /// Subscribes to `offer` as a current viewer and records each video
    /// frame with its group. Once a second it reports the newest frame it
    /// received and that it received `share` of the frames: below 1, a path
    /// that loses the rest.
    async fn watch_recording_groups(
        offer: MoqOffer,
        nick: &'static str,
        share: f64,
        seen: Arc<Mutex<Vec<Seen>>>,
    ) -> Result<()> {
        let endpoint = bind_endpoint(true, false).await?;
        let conn = endpoint.connect(offer.addr.clone(), ALPN).await?;
        let (mut ctrl_send, mut ctrl_recv) = conn.open_bi().await?;
        let subscribe = ControlMsg::Subscribe {
            stream_id: offer.stream_id,
            token: offer.token,
            nick: nick.into(),
            decoders: Some(vec![VideoFormat::H264.name().into()]),
        };
        write_control(&mut ctrl_send, &subscribe).await?;
        ensure!(matches!(
            read_control(&mut ctrl_recv).await?,
            ControlMsg::SubscribeOk { .. }
        ));
        let newest = Arc::new(AtomicU64::new(0));
        let received = Arc::new(AtomicU64::new(0));
        let reader = tokio::spawn({
            let (conn, newest, received) = (conn.clone(), newest.clone(), received.clone());
            async move {
                while let Ok(mut recv) = conn.accept_uni().await {
                    let (seen, newest, received) = (seen.clone(), newest.clone(), received.clone());
                    tokio::spawn(async move {
                        let mut header = [0u8; 10];
                        if recv.read_exact(&mut header).await.is_err()
                            || header[0] != TRACK_VIDEO_TAGGED
                        {
                            return;
                        }
                        let group = u64::from_be_bytes(header[1..9].try_into().unwrap());
                        while let Ok(Some((_, pts_ms, keyframe, payload))) =
                            read_object(&mut recv).await
                        {
                            seen.lock().unwrap().push((group, keyframe, payload));
                            received.fetch_add(1, Relaxed);
                            newest.fetch_max(pts_ms + 1, Relaxed);
                        }
                    });
                }
            }
        });
        loop {
            let frames = (received.load(Relaxed) as f64 * share) as u64;
            let telemetry = ControlMsg::Telemetry {
                decoded_fps: 60,
                buffer_ms: 50,
                acked_bytes: frames * 1_000,
                acked_frames: frames,
                dropped_groups: 0,
                request_keyframe: false,
                newest_pts_ms: newest.load(Relaxed).checked_sub(1),
                decoders: None,
            };
            if write_control(&mut ctrl_send, &telemetry).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        reader.abort();
        Ok(())
    }

    /// The tracks a viewer got, in group order: each group's track (by its
    /// payload), checking that no group mixes tracks and that the viewer
    /// saw consecutive groups from 1, each starting with a keyframe.
    fn tracks_by_group(seen: &[Seen]) -> Result<Vec<Vec<u8>>> {
        let mut groups: std::collections::BTreeMap<u64, (bool, Vec<u8>)> = Default::default();
        for (group, keyframe, payload) in seen {
            let entry = groups.entry(*group).or_insert((false, payload.clone()));
            entry.0 |= *keyframe;
            ensure!(entry.1 == *payload, "group {group} mixes tracks");
        }
        let ids: Vec<u64> = groups.keys().copied().collect();
        ensure!(
            ids.iter().copied().eq(1..=ids.len() as u64),
            "groups were not consecutive from 1: {ids:?}"
        );
        ensure!(
            groups.values().all(|(keyframe, _)| *keyframe),
            "a group came without its keyframe"
        );
        Ok(groups.into_values().map(|(_, track)| track).collect())
    }

    /// The tracks in `tracks`, each run of groups of one track once.
    fn runs(tracks: &[Vec<u8>]) -> Vec<&[u8]> {
        let mut runs: Vec<&[u8]> = Vec::new();
        for track in tracks {
            if runs.last() != Some(&track.as_slice()) {
                runs.push(track);
            }
        }
        runs
    }

    /// Ana and Lia watch on clean paths, Lia from a version without
    /// simulcast; Eli's path loses 90% of the top track. Eli moves to the
    /// low track at its first keyframe and back to the top track at the top
    /// track's next keyframe once the low encoder stops; the others only
    /// ever get the top track, and nobody sees a gap in its groups.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn each_viewer_gets_one_track_and_moves_at_a_keyframe_of_the_other() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-simulcast-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let host = MediaEndpoint::bind(true, MediaPorts::default(), log.clone()).await?;
        let top_requests = Arc::new(AtomicU64::new(0));
        let low_requests = Arc::new(AtomicU64::new(0));
        let counter = |requests: &Arc<AtomicU64>| -> Arc<dyn Fn() + Send + Sync> {
            let requests = requests.clone();
            Arc::new(move || {
                requests.fetch_add(1, Relaxed);
            })
        };
        let publisher = Publisher::start_on(
            host.clone(),
            Uuid::new_v4(),
            "H264".into(),
            1920,
            1080,
            60,
            false,
            log.clone(),
            counter(&top_requests),
        )?;
        publisher.enable_simulcast(4_500, counter(&low_requests));
        let (ana, eli) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
        let lia = Arc::new(Mutex::new(Vec::new()));
        let watch = |nick, share, seen: &Arc<Mutex<Vec<Seen>>>| -> Result<_> {
            let offer = publisher.create_invite(4)?;
            Ok(tokio::spawn(watch_recording_groups(offer, nick, share, seen.clone())))
        };
        let viewers = [
            watch("Ana", 1.0, &ana)?,
            watch("Eli", 0.1, &eli)?,
            tokio::spawn(watch_as_older_viewer(publisher.create_invite(4)?, lia.clone())),
        ];
        eventually(5, "the viewers did not connect", || {
            let peers = publisher.peers_snapshot();
            peers.len() == 3 && peers.iter().all(|peer| peer.conn_state() == ConnState::Connected)
        })
        .await?;
        let ana_peer = publisher
            .peers_snapshot()
            .into_iter()
            .find(|peer| peer.nick.lock().unwrap().as_deref() == Some("Ana"))
            .context("Ana not found")?;
        let mut ana_worst_loss = 0.0f64;

        // The media side: a GOP every half second on each track, the low
        // encoder started when the publisher asks and stopped 3 s later.
        let (t0, mut low_frames, mut low_since) = (Instant::now(), None::<u64>, None);
        let mut top_requests_at_stop = None;
        for frame in 0..60 * 12u64 {
            if let Some(loss) = ana_peer.telemetry.lock().unwrap().frame_loss {
                ana_worst_loss = ana_worst_loss.max(loss);
            }
            let pts_ms = frame * 1000 / 60;
            publisher.push_video(VideoFormat::H264, pts_ms, frame % 30 == 0, b"top".to_vec());
            if let Some(low) = low_frames.as_mut() {
                publisher.push_track_video(
                    Track::Low,
                    VideoFormat::H264,
                    pts_ms,
                    *low % 30 == 0,
                    b"low".to_vec(),
                );
                *low += 1;
            }
            let now = Instant::now();
            match (publisher.low_encoder(now), low_since) {
                (LowEncoder::Start, None) => {
                    publisher.low_starting();
                    low_frames = Some(0);
                    low_since = Some(now);
                }
                (_, Some(since))
                    if top_requests_at_stop.is_none()
                        && now.duration_since(since) >= Duration::from_secs(3) =>
                {
                    top_requests_at_stop = Some(top_requests.load(Relaxed));
                    publisher.low_stopped(now);
                }
                _ => {}
            }
            if top_requests_at_stop.is_some() && publisher.viewers_on(Track::Low) == 0 {
                low_frames = None;
            }
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                t0 + Duration::from_micros((frame + 1) * 16_666),
            ))
            .await;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        for viewer in viewers {
            viewer.abort();
        }
        drop(publisher);
        let text = log.export();
        let _ = std::fs::remove_dir_all(&temp_dir);

        let top_at_stop = top_requests_at_stop.context("the low encoder never started")?;
        let eli = tracks_by_group(&eli.lock().unwrap())?;
        assert_eq!(runs(&eli), [&b"top"[..], b"low", b"top"], "Eli's tracks");
        assert!(
            top_requests.load(Relaxed) > top_at_stop,
            "moving Eli back did not ask the top track for a keyframe"
        );
        let ana = tracks_by_group(&ana.lock().unwrap())?;
        assert_eq!(runs(&ana), [&b"top"[..]], "Ana's tracks");
        // Only frames of her own track count as offered to her: counting the
        // low track's frames too would show half of them lost.
        assert!(ana_worst_loss < 0.2, "Ana's frame loss reached {ana_worst_loss}");
        let lia = lia.lock().unwrap();
        assert!(!lia.is_empty(), "the older viewer got no frame");
        assert!(lia.iter().all(|frame| frame.payload.as_slice() == b"top"));
        assert_eq!(text.matches("trilha de vídeo: alta → baixa").count(), 1, "{text}");
        assert_eq!(text.matches("trilha de vídeo: baixa → alta").count(), 1, "{text}");
        Ok(())
    }

    /// Pushes 60 fps video with a keyframe every second, from frame `*next`
    /// until `until`.
    async fn push_until(publisher: &Publisher, t0: Instant, next: &mut u64, until: Instant) {
        while t0 + Duration::from_micros(*next * 16_666) < until {
            let keyframe = next.is_multiple_of(60);
            let size = if keyframe { 6_000 } else { 600 };
            publisher.push_video(
                VideoFormat::H264,
                *next * 1000 / 60,
                keyframe,
                vec![0x5A; size],
            );
            *next += 1;
            tokio::time::sleep_until(tokio::time::Instant::from_std(
                t0 + Duration::from_micros(*next * 16_666),
            ))
            .await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_viewer_whose_video_queues_up_is_capped_then_released() -> Result<()> {
        let temp_dir = std::env::temp_dir().join(format!("janjinha-lag-{}", Uuid::new_v4()));
        let log = Diagnostics::open(Some(&temp_dir));
        init_runtime(Handle::current());
        let pub_log = log.clone();
        let publisher = tokio::task::spawn_blocking(move || {
            Publisher::start(
                Uuid::new_v4(),
                true,
                "H264".into(),
                1280,
                720,
                60,
                false,
                pub_log,
                Arc::new(|| {}),
            )
        })
        .await??;
        let offer = publisher.create_invite(4)?;
        let delay_ms = Arc::new(AtomicU64::new(0));
        let arrivals = Arc::new(Mutex::new(Vec::<Arrival>::new()));
        let viewer = tokio::spawn(watch_with_delayed_reports(
            offer,
            delay_ms.clone(),
            arrivals.clone(),
        ));
        let deadline = Instant::now() + Duration::from_secs(5);
        let peer = loop {
            if let Some(peer) = publisher.peers_snapshot().into_iter().next()
                && peer.lag.lock().unwrap().is_some()
            {
                break peer;
            }
            ensure!(Instant::now() < deadline, "the viewer did not subscribe");
            tokio::time::sleep(Duration::from_millis(5)).await;
        };
        let capped = || {
            peer.lag
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(LagCap::is_capped)
        };
        // Frames the cap holds back show up as lost once the viewer reports
        // a newer frame: by then the reports may already have caught up.
        let mut worst_loss = 0.0f64;
        let mut note_loss = || {
            let loss = peer.telemetry.lock().unwrap().frame_loss.unwrap_or(0.0);
            worst_loss = worst_loss.max(loss);
        };
        let pts_now = |t0: Instant| t0.elapsed().as_millis() as u64;
        let (t0, mut next) = (Instant::now(), 0);

        // A viewer that keeps up is never capped.
        push_until(&publisher, t0, &mut next, t0 + Duration::from_secs(3)).await;
        ensure!(!capped(), "capped a viewer that keeps up");

        // Its reports fall 1.5 s behind: the cap engages and holds video back,
        // yet a keyframe still gets through every few seconds.
        delay_ms.store(1_500, Relaxed);
        let mut engaged = None;
        for second in 4..=9 {
            push_until(&publisher, t0, &mut next, t0 + Duration::from_secs(second)).await;
            note_loss();
            if engaged.is_none() && capped() {
                engaged = Some((Instant::now(), pts_now(t0)));
            }
        }
        let (engaged_at, engaged_pts) = engaged.context("the cap never engaged")?;
        let held_back = {
            let arrivals = arrivals.lock().unwrap();
            let pushed = (pts_now(t0) - engaged_pts) * 60 / 1000;
            let got = arrivals
                .iter()
                .filter(|(_, pts, _)| *pts >= engaged_pts)
                .count() as u64;
            let keyframes = arrivals
                .iter()
                .filter(|(at, _, keyframe)| *keyframe && *at > engaged_at)
                .count();
            ensure!(keyframes >= 1, "no keyframe reached the capped viewer");
            pushed.saturating_sub(got)
        };
        ensure!(held_back > 60, "the cap held back only {held_back} frames");

        // Its reports catch up: the cap lets go and every frame flows again.
        delay_ms.store(0, Relaxed);
        let mut second = 9;
        while capped() {
            second += 1;
            ensure!(
                second <= 18,
                "the cap was still on 9 s after the reports caught up"
            );
            push_until(&publisher, t0, &mut next, t0 + Duration::from_secs(second)).await;
            note_loss();
        }
        ensure!(
            worst_loss > 0.5,
            "frames the cap held back did not count as lost: {worst_loss}"
        );
        // From the first keyframe after the release on, every frame arrives.
        let from_pts = pts_now(t0) + 1_000;
        push_until(
            &publisher,
            t0,
            &mut next,
            t0 + Duration::from_secs(second + 3),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let pushed = (0..next).filter(|i| i * 1000 / 60 >= from_pts).count();
        let got = arrivals
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, pts, _)| *pts >= from_pts)
            .count();
        ensure!(
            pushed >= 60 && got == pushed,
            "after the release {got} of {pushed} frames arrived"
        );

        let text = log.export();
        viewer.abort();
        drop(publisher);
        let _ = std::fs::remove_dir_all(&temp_dir);
        assert_eq!(
            text.matches("limite de atraso ativado").count(),
            1,
            "{text}"
        );
        assert_eq!(
            text.matches("limite de atraso desativado").count(),
            1,
            "{text}"
        );
        Ok(())
    }
}
