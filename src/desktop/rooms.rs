use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, ensure};
use axum::{Json, extract::State};
use eframe::egui::{self, RichText, Vec2};
use iroh::EndpointId;
use janjinha_core::{
    forwarding::{DEFAULT_COPIES, Pair, Plan, Planner, Refusal, Via},
    route::Route,
};
use tokio::{runtime::Handle, task::AbortHandle};
use uuid::Uuid;

use crate::{
    Answer, Host, Invitation, Remove, Status, answer, invite_stream,
    moq::{ConnState, MediaEndpoint, Relay},
    network::{self, ForwardingReport, NetworkReport, PathProbes, PathReport, WatchReport},
    preferences::{Preferences, read_config, write_config},
    profile::{
        ASSET_BYTES, BadgeLevels, FULL_AVATAR_BYTES, Nameplate, Profile, ProfileImages,
        RoomProfile, decode_image,
    },
    remove,
    room::{LiveStream, Member, PeerMessage, RecentRoom, Room, RoomEvent, StreamKey},
    signal::{Kind, Signal},
    stop,
};

use super::{
    avatar::{self, ImageCache},
    code_edit,
    cues::{Cue, Cues},
    primary_button, profile_ui,
    style::{Icon, icon, palette},
    watch::{WatchEvent, WatchGrid},
};

async fn join_input(
    input: String,
    nick: String,
    lan: bool,
    log: crate::diagnostics::Diagnostics,
) -> Result<Room> {
    if crate::room::is_invite(input.trim().trim_start_matches('<')) {
        return Room::join(input, nick, lan, log).await;
    }
    ensure!(
        !lan,
        "Em LAN, use o link completo ou abra uma sala recente."
    );
    let link =
        tokio::task::spawn_blocking(move || crate::directory::resolve_invite(&input)).await??;
    Room::join(link, nick, false, log).await
}

const WATCH_TIMEOUT: Duration = Duration::from_secs(45);
const RECENT_LIMIT: usize = 12;
const RECENT_FILE: &str = "salas.json";

pub(super) struct Live {
    pub key: StreamKey,
    pub nick: String,
    pub title: String,
    pub profile: Profile,
    revision: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WatchPhase {
    Waiting,
    Negotiating,
    Watching,
    Failed,
}

struct Reception {
    request: Uuid,
    since: Instant,
    phase: WatchPhase,
    revision: u64,
    /// The friend forwarding this broadcast, when not received straight.
    via: Option<Forwarder>,
}

/// A friend passing a broadcast on to this app.
#[derive(Clone, Copy, PartialEq)]
struct Forwarder {
    member: Uuid,
    media: EndpointId,
}

/// A broadcast this app passes on to a friend.
struct Forwarded {
    key: StreamKey,
    /// This app's reception the relay was made from.
    source: Uuid,
    pair: Pair<EndpointId>,
    relay: Arc<Relay>,
    /// The friend's invitation on the relay.
    token: Uuid,
}

/// How long the app keeps away from a friend whose forwarding failed: 30 s,
/// doubling with each failure up to 8 min.
fn forward_backoff(failures: u32) -> Duration {
    Duration::from_secs(30 << failures.saturating_sub(1).min(4))
}

#[derive(Clone, Copy)]
struct Transmission {
    stream: Uuid,
    revision: u64,
    peer: Option<Uuid>,
}

enum Task {
    Opened(Result<Room>, bool),
    Closed,
    Keyword(Result<String>),
    Offered {
        to: Uuid,
        request: Uuid,
        stream: Uuid,
        result: Result<Invitation>,
    },
    Answered {
        to: Uuid,
        request: Uuid,
        stream: Uuid,
        peer: Uuid,
        result: Result<()>,
    },
}

enum RoomAction {
    Open(RoomTarget),
    Forget(usize),
    Clear(bool),
}

#[derive(Clone)]
enum RoomTarget {
    Create(String),
    Invite(String),
    Recent(RecentRoom),
}

struct ReconnectState {
    target: RoomTarget,
    attempt: u32,
    next_at: Instant,
}

const MAX_RECONNECT_ATTEMPTS: u32 = 20;

#[derive(Default)]
struct PublishedProfile {
    avatar: Option<Vec<u8>>,
    banner: Option<Vec<u8>>,
    profile: RoomProfile,
    images: ProfileImages,
    creator: Option<(Uuid, String)>,
    badge_identity: Option<(Uuid, iroh::PublicKey, crate::profile::recognition::Grants)>,
}

impl PublishedProfile {
    fn update(&mut self, preferences: &Preferences, room: &Room) {
        let creator = preferences
            .creator_code
            .as_ref()
            .filter(|_| !preferences.profile.hidden_badges.creator)
            .map(|code| (room.id, code.as_str()));
        if self.creator.as_ref().map(|(id, code)| (*id, code.as_str())) != creator {
            self.profile.creator_proof = creator.and_then(|(_, code)| room.creator_proof(code));
            self.creator = creator.map(|(id, code)| (id, code.to_owned()));
        }
        self.profile.style.clone_from(&preferences.profile);
        self.profile.style.member_since = preferences
            .first_profile_date
            .filter(|_| !preferences.hide_member_since);
        let hidden = preferences.profile.hidden_badges;
        let mut grants = preferences.badge_grants.clone();
        if hidden.ambassador {
            grants.ambassador = None;
        }
        if hidden.pioneer {
            grants.pioneer = None;
        }
        let identity = preferences
            .badge_identity
            .as_ref()
            .filter(|_| !grants.is_empty());
        let badge_identity = identity.map(|key| (room.id, key.public(), grants.clone()));
        if self.badge_identity != badge_identity {
            self.profile.recognition = identity.and_then(|key| room.recognition(key, grants));
            self.badge_identity = badge_identity;
        }
        self.profile.age = preferences
            .first_profile_date
            .filter(|_| !hidden.age)
            .map(|date| crate::profile::account_age(date, chrono::Local::now().date_naive()))
            .filter(|&age| age > 0);
        if hidden.faction {
            self.profile.style.faction = None;
        }
        if self.avatar != preferences.avatar || self.banner != preferences.banner {
            self.avatar.clone_from(&preferences.avatar);
            self.banner.clone_from(&preferences.banner);
            self.images = avatar::room_images(self.avatar.as_deref(), self.banner.as_deref());
            self.profile.animated_avatar = self.avatar.as_deref().is_some_and(|data| {
                matches!(image::guess_format(data), Ok(image::ImageFormat::Gif))
            });
            self.profile.avatar = self
                .avatar
                .as_deref()
                .and_then(avatar::thumbnail)
                .and_then(|thumb| ProfileImages::new(Some(&thumb), None).avatar);
            self.profile.images = (!self.images.empty()).then(Uuid::new_v4);
        }
    }
}

#[derive(Default)]
struct ProfileCard {
    member: Option<Uuid>,
    requested: Option<(Uuid, Instant)>,
    assets: Option<CardImages>,
    enlarged: bool,
    preview: ImageCache,
    avatar: ImageCache,
    banner: ImageCache,
}

struct CardImages {
    version: Uuid,
    avatar: Option<Vec<u8>>,
    banner: Option<Vec<u8>>,
}

struct AnimatedAvatar {
    version: Uuid,
    requested: Instant,
    bytes: Option<Vec<u8>>,
}

pub struct Rooms {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<(Uuid, Task)>,
    rx: mpsc::Receiver<(Uuid, Task)>,
    generation: Uuid,
    room: Option<Room>,
    reopened: bool,
    keyword_busy: bool,
    profile: PublishedProfile,
    profile_card: ProfileCard,
    participants_open: bool,
    /// The network report last sent to the room, and when.
    network_sent: Option<(NetworkReport, Instant)>,
    network_checked: Option<Instant>,
    /// The route map's shape as last logged.
    route_map_logged: Option<String>,
    /// When each member's network report last changed: it dates the ages
    /// of the paths in it.
    report_seen: HashMap<Uuid, (Option<NetworkReport>, Instant)>,
    /// Idle connections to the room's members, so the room knows the route
    /// between every pair of friends.
    probes: PathProbes,
    /// Friend forwarding: who should forward which broadcast to whom.
    planner: Planner<EndpointId>,
    plan: Plan<EndpointId>,
    plan_logged: Option<String>,
    /// Broadcasts this app passes on, by friend and request.
    forwarding: HashMap<(Uuid, Uuid), Forwarded>,
    /// The user lets this app forward friends' broadcasts.
    forward_streams: bool,
    /// Friends whose forwarding failed for a broadcast: how often, and
    /// until when not to ask them again.
    forward_failures: HashMap<(StreamKey, EndpointId), (u32, Instant)>,
    avatars: HashMap<Uuid, ImageCache>,
    animated_avatars: HashMap<Uuid, AnimatedAvatar>,
    recent: Vec<RecentRoom>,
    cues: Cues,
    heard_viewers: HashMap<(Uuid, Uuid), Instant>,
    receptions: HashMap<StreamKey, Reception>,
    transmissions: HashMap<(Uuid, Uuid), Transmission>,
    dismissed: HashSet<StreamKey>,
    menu: Option<bool>,
    busy: bool,
    opening: Option<AbortHandle>,
    confirm_clear: bool,
    title: String,
    link: String,
    error: Option<String>,
    reconnect: Option<ReconnectState>,
    reconnecting: Option<(RoomTarget, u32)>,
}

impl Rooms {
    pub fn new(host: Arc<Host>, runtime: Handle) -> Self {
        let (tx, rx) = mpsc::channel();
        let cues = Cues::new(&runtime, host.log.clone());
        let mut recent: Vec<RecentRoom> = read_config(RECENT_FILE);
        recent.truncate(RECENT_LIMIT);
        Self {
            host,
            runtime,
            tx,
            rx,
            generation: Uuid::new_v4(),
            room: None,
            reopened: false,
            keyword_busy: false,

            profile: PublishedProfile::default(),
            profile_card: ProfileCard::default(),
            participants_open: false,
            network_sent: None,
            network_checked: None,
            route_map_logged: None,
            report_seen: HashMap::new(),
            probes: PathProbes::default(),
            planner: Planner::default(),
            plan: Plan::default(),
            plan_logged: None,
            forwarding: HashMap::new(),
            forward_streams: true,
            forward_failures: HashMap::new(),
            avatars: HashMap::new(),
            animated_avatars: HashMap::new(),
            recent,
            cues,
            heard_viewers: HashMap::new(),
            receptions: HashMap::new(),
            transmissions: HashMap::new(),
            dismissed: HashSet::new(),
            menu: None,
            busy: false,
            opening: None,
            confirm_clear: false,
            title: String::new(),
            link: String::new(),
            error: None,
            reconnect: None,
            reconnecting: None,
        }
    }

    pub fn close_participants(&mut self) {
        self.participants_open = false;
    }

    pub fn needs_poll(&self) -> bool {
        self.room.is_some() || self.busy || self.reconnect.is_some()
    }

    pub fn active(&self) -> bool {
        self.room.is_some()
    }

    pub fn file_peers(
        &mut self,
        endpoint: &iroh::Endpoint,
    ) -> Option<(Uuid, Vec<(String, iroh::EndpointAddr)>)> {
        let room = self.room.as_mut()?;
        room.publish_file_contact(endpoint);
        let peers = room
            .members
            .iter()
            .filter(|member| member.id != room.id)
            .filter_map(|member| {
                Some((
                    member.nick.clone(),
                    member.file_contact.as_ref()?.address.clone(),
                ))
            })
            .collect();
        Some((room.file_scope(), peers))
    }

    pub fn activity(&self, status: &Status, watch: usize) -> super::activity::Sample {
        let Some(room) = self.room.as_ref() else {
            return super::activity::Sample::default();
        };
        super::activity::Sample {
            room: Some(room.id),
            alone: room.members.len() < 2,
            hosted: room.creator && room.members.len() >= 2,
            reopened: self.reopened,
            lan: room.is_lan(),
            broadcast: status.broadcasts.len(),
            broadcast_with_viewers: status
                .broadcasts
                .iter()
                .any(|stream| stream.peers.iter().any(|peer| peer.state == "connected")),
            watch,
        }
    }

    fn submit(
        &self,
        ctx: &egui::Context,
        task: impl Future<Output = Task> + Send + 'static,
    ) -> AbortHandle {
        let generation = self.generation;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.runtime
            .spawn(async move {
                let _ = tx.send((generation, task.await));
                ctx.request_repaint();
            })
            .abort_handle()
    }

    fn open_room(&mut self, ctx: &egui::Context, nick: &str, target: RoomTarget) {
        self.generation = Uuid::new_v4();
        self.busy = true;
        self.error = None;
        self.confirm_clear = false;
        let nick = nick.to_owned();
        let lan = self.host.options.lan;
        let log = self.host.log.clone();
        self.opening = Some(self.submit(ctx, async move {
            let reopened = matches!(target, RoomTarget::Recent(_));
            Task::Opened(
                match target {
                    RoomTarget::Create(title) => Room::create(title, nick, lan, log).await,
                    RoomTarget::Invite(link) => join_input(link, nick, lan, log).await,
                    RoomTarget::Recent(room) => Room::reopen(room, nick, lan, log).await,
                },
                reopened,
            )
        }));
    }

    fn cancel_open(&mut self) {
        if let Some(task) = self.opening.take() {
            task.abort();
            self.generation = Uuid::new_v4();
            self.busy = false;
            self.host.log.info("sala", "Entrada cancelada.");
        }
    }

    fn update_recent(&mut self, update: impl FnOnce(&mut Vec<RecentRoom>)) {
        update(&mut self.recent);
        match write_config(RECENT_FILE, &self.recent) {
            Ok(()) => self.error = None,
            Err(error) => {
                let message = format!("Não foi possível salvar as salas recentes · {error}");
                self.host.log.warn("sala", &message);
                self.error = Some(message);
            }
        }
    }

    pub fn open_invite(&mut self, ctx: &egui::Context, nick: &str, link: String) {
        self.open_room(ctx, nick, RoomTarget::Invite(link));
    }

    pub fn close_room(&mut self, ctx: &egui::Context, watch: &mut WatchGrid) {
        self.reconnect = None;
        self.reconnecting = None;
        let room = self.room.take();
        self.participants_open = false;
        self.network_sent = None;
        self.route_map_logged = None;
        self.report_seen.clear();
        self.probes = PathProbes::default();
        self.planner = Planner::default();
        self.plan = Plan::default();
        self.plan_logged = None;
        self.forwarding.clear();
        self.forward_failures.clear();
        self.profile_card = ProfileCard::default();
        self.avatars.clear();
        self.animated_avatars.clear();
        if let Some(room) = room.as_ref().filter(|room| room.creator) {
            let bookmark = room.bookmark();
            self.update_recent(|recent| {
                if let Some(saved) = recent.iter_mut().find(|saved| saved.same_room(&bookmark)) {
                    *saved = bookmark;
                }
            });
        }
        watch.sync_catalogue(ctx, &[]);
        self.keyword_busy = false;
        self.receptions.clear();
        self.transmissions.clear();
        self.heard_viewers.clear();
        self.dismissed.clear();
        self.generation = Uuid::new_v4();
        self.menu = None;
        self.busy = true;
        self.host
            .log
            .info("sala", "Sala encerrada neste aplicativo.");
        let host = self.host.clone();
        self.submit(ctx, async move {
            if let Some(room) = room {
                room.close().await;
            }
            let _ = stop(State(host)).await;
            Task::Closed
        });
    }

    pub fn sync(
        &mut self,
        ctx: &egui::Context,
        status: &Status,
        watch: &mut WatchGrid,
        preferences: &Preferences,
        badges: BadgeLevels,
    ) {
        self.prune_transmissions(status);
        while let Ok((generation, task)) = self.rx.try_recv() {
            self.task(ctx, generation == self.generation, task);
        }
        let Some(room) = &mut self.room else {
            if self.opening.is_none()
                && let Some(pending) = &self.reconnect
                && Instant::now() >= pending.next_at
            {
                let pending = self.reconnect.take().unwrap();
                let next_attempt = pending.attempt + 1;
                self.reconnecting = Some((pending.target.clone(), next_attempt));
                self.host.log.info(
                    "sala",
                    format_args!(
                        "Tentando reconectar à sala (tentativa {next_attempt}/{MAX_RECONNECT_ATTEMPTS})..."
                    ),
                );
                self.open_room(ctx, preferences.nick.as_str(), pending.target);
                self.error = Some(format!(
                    "Conexão com a sala perdida · reconectando ({next_attempt}/{MAX_RECONNECT_ATTEMPTS})..."
                ));
            }
            watch.take_events();
            return;
        };
        let nick = preferences.nick.as_str();
        self.forward_streams = preferences.forward_streams;
        let auto_watch = preferences.auto_watch;
        let room_sounds = preferences.room_sounds;
        self.profile.update(preferences, room);
        let mut published_badges = preferences.profile.hidden_badges.apply(badges);
        published_badges.broadcast_seconds = (published_badges.broadcast_seconds / 60) * 60;
        published_badges.watch_seconds = (published_badges.watch_seconds / 60) * 60;
        self.profile.profile.badges = published_badges;
        room.publish(
            status
                .broadcasts
                .iter()
                .map(|stream| LiveStream {
                    id: stream.id,
                    title: stream.title.clone(),
                    revision: stream.revision,
                })
                .collect(),
            nick,
            &self.profile.profile,
            &self.profile.images,
        );
        let now = Instant::now();
        let ticked = self
            .network_checked
            .is_none_or(|at| now.duration_since(at) >= Duration::from_secs(1));
        if ticked {
            self.network_checked = Some(now);
            let media = MediaEndpoint::current(room.is_lan());
            let forwarding = ForwardingReport {
                forwards: preferences.forward_streams,
                max_copies: DEFAULT_COPIES,
                leaving: false,
                spare_upload_kbps: None,
                broadcast_kbps: broadcast_kbps(status),
                watching: watching_report(&self.receptions, &room.members, watch),
            };
            let next = network::report(
                media.as_deref(),
                network::facts().as_ref(),
                Some(forwarding),
            );
            let last = self.network_sent.as_ref();
            if network::worth_publishing(
                last.map(|(report, _)| report),
                &next,
                last.map_or(Duration::MAX, |(_, at)| now.duration_since(*at)),
            ) && room.publish_network(next.clone())
            {
                self.network_sent = Some((next, now));
            }
            for end in self
                .probes
                .sync(&self.runtime, media.as_ref(), &room.members, now)
            {
                if let Some(error) = end.error {
                    self.host.log.info(
                        "rede",
                        format_args!(
                            "Sonda de rota com {} não conectou · {error}",
                            endpoint_nick(&room.members, &end.friend)
                        ),
                    );
                }
            }
            let seen = self
                .report_seen
                .iter()
                .map(|(&id, &(_, at))| (id, at))
                .collect();
            self.plan = self
                .planner
                .update(now, &network::planner_room(&room.members, &seen, now));
            let text = plan_text(&self.plan, &room.members);
            if text != self.plan_logged {
                if let Some(text) = &text {
                    self.host.log.info("rede", text);
                } else if self.plan_logged.is_some() {
                    self.host
                        .log
                        .info("rede", "Encaminhamento · ninguém precisa mais");
                }
                self.plan_logged = text;
            }
        }
        while let Some(event) = self.room.as_mut().and_then(Room::event) {
            self.room_event(ctx, status, watch, nick, room_sounds, event);
        }
        if self.room.as_ref().is_some_and(Room::disconnected) {
            let target = self.room.as_ref().and_then(|room| {
                if room.creator {
                    Some(RoomTarget::Recent(room.bookmark()))
                } else {
                    room.invite_link().ok().map(RoomTarget::Invite)
                }
            });
            self.close_room(ctx, watch);
            if let Some(target) = target {
                self.host.log.warn(
                    "sala",
                    "Conexão com a sala perdida · iniciando reconexão automática com backoff.",
                );
                self.reconnect = Some(ReconnectState {
                    target,
                    attempt: 0,
                    next_at: Instant::now() + Duration::from_secs(1),
                });
                self.error = Some("Conexão com a sala perdida · reconectando...".into());
            } else {
                self.error = Some("A conexão com a sala foi encerrada.".into());
            }
            return;
        }
        self.viewer_cues(status, room_sounds);
        for event in watch.take_events() {
            self.watch_event(ctx, watch, event);
        }
        if ticked {
            self.prune_forwarding();
            self.follow_plan(ctx, watch);
        }
        let expired: Vec<_> = self
            .receptions
            .iter()
            .filter_map(|(&key, reception)| {
                (matches!(
                    reception.phase,
                    WatchPhase::Waiting | WatchPhase::Negotiating
                ) && reception.since.elapsed() >= WATCH_TIMEOUT)
                    .then_some(key)
            })
            .collect();
        for key in expired {
            self.fail_watch(
                ctx,
                watch,
                key,
                "A negociação da transmissão demorou para responder.".into(),
            );
        }
        if auto_watch {
            for live in self.live() {
                if !watch.can_join() {
                    break;
                }
                if !self.receptions.contains_key(&live.key) && !self.dismissed.contains(&live.key) {
                    if let Err(error) = self.watch_stream(watch, live.key) {
                        self.error = Some(error.to_string());
                        break;
                    }
                }
            }
        }
    }

    fn room_event(
        &mut self,
        ctx: &egui::Context,
        status: &Status,
        watch: &mut WatchGrid,
        nick: &str,
        room_sounds: bool,
        event: RoomEvent,
    ) {
        match event {
            RoomEvent::State { mut members } => {
                if let Some(room) = &mut self.room {
                    if room_sounds && !room.members.is_empty() {
                        if members.iter().any(|member| {
                            member.id != room.id
                                && room.members.iter().all(|previous| previous.id != member.id)
                        }) {
                            self.cues.play(Cue::RoomJoined);
                        }
                        if room.members.iter().any(|member| {
                            member.id != room.id && members.iter().all(|next| next.id != member.id)
                        }) {
                            self.cues.play(Cue::RoomLeft);
                        }
                    }
                    room.validate_file_contacts(&mut members);
                    let now = Instant::now();
                    self.report_seen
                        .retain(|id, _| members.iter().any(|member| member.id == *id));
                    for member in &members {
                        let seen = self.report_seen.get(&member.id);
                        if seen.is_none_or(|(report, _)| *report != member.network) {
                            self.report_seen
                                .insert(member.id, (member.network.clone(), now));
                        }
                    }
                    room.members = members;
                    let shape = network::route_map(&room.members, false);
                    if shape.is_some() && shape != self.route_map_logged {
                        if let Some(map) = network::route_map(&room.members, true) {
                            self.host.log.info("rede", map);
                        }
                        self.route_map_logged = shape;
                    }
                }
                self.reconcile(ctx, status, watch);
            }
            RoomEvent::ProfileImages {
                member,
                version,
                images,
            } => {
                if let Some(avatar) = self
                    .animated_avatars
                    .get_mut(&member)
                    .filter(|avatar| avatar.version == version)
                {
                    avatar.bytes = images
                        .avatar
                        .as_deref()
                        .and_then(|data| decode_image(data, FULL_AVATAR_BYTES));
                }
                if self.profile_card.member == Some(member)
                    && self
                        .profile_card
                        .requested
                        .is_some_and(|(expected, _)| expected == version)
                {
                    self.profile_card.assets = Some(CardImages {
                        version,
                        avatar: images
                            .avatar
                            .as_deref()
                            .and_then(|data| decode_image(data, FULL_AVATAR_BYTES)),
                        banner: images
                            .banner
                            .as_deref()
                            .and_then(|data| decode_image(data, ASSET_BYTES)),
                    });
                }
            }
            RoomEvent::Peer { from, message } => {
                self.peer_message(ctx, from, message, watch, nick, status)
            }
            _ => {}
        }
    }

    fn viewer_cues(&mut self, status: &Status, enabled: bool) {
        let now = Instant::now();
        let mut joined = false;
        for (&(member, _), transmission) in &self.transmissions {
            let connected = status.broadcasts.iter().any(|stream| {
                stream.id == transmission.stream
                    && stream
                        .peers
                        .iter()
                        .any(|peer| Some(peer.id) == transmission.peer && peer.state == "connected")
            });
            if connected {
                joined |= self
                    .heard_viewers
                    .insert((transmission.stream, member), now)
                    .is_none();
            }
        }
        let before = self.heard_viewers.len();
        // A change of quality briefly reconnects the same spectator.
        self.heard_viewers
            .retain(|_, seen| now.duration_since(*seen) < Duration::from_secs(2));
        if enabled && joined {
            self.cues.play(Cue::ViewerJoined);
        }
        if enabled && self.heard_viewers.len() < before {
            self.cues.play(Cue::ViewerLeft);
        }
    }

    fn reconcile(&mut self, ctx: &egui::Context, status: &Status, watch: &mut WatchGrid) {
        let catalogue = self.live();
        watch.sync_catalogue(ctx, &catalogue);
        let live: HashMap<_, _> = catalogue
            .iter()
            .map(|item| (item.key, item.revision))
            .collect();
        self.receptions.retain(|key, _| live.contains_key(key));
        self.dismissed.retain(|key| live.contains_key(key));
        self.prune_transmissions(status);
        let changed: Vec<_> = self
            .receptions
            .iter()
            .filter_map(|(&key, reception)| {
                let revision = *live.get(&key)?;
                (revision != reception.revision).then_some((key, revision))
            })
            .collect();
        for (key, revision) in changed {
            self.reconnect(ctx, watch, key, revision);
        }
    }

    fn prune_transmissions(&mut self, status: &Status) {
        let Some(room) = &self.room else {
            return;
        };
        let mut removed = Vec::new();
        self.transmissions.retain(|(to, request), transmission| {
            let failed = transmission.peer.is_some_and(|peer| {
                status.broadcasts.iter().any(|item| item.id == transmission.stream
                    && item.revision == transmission.revision
                    && item.peers.iter().any(|item| item.id == peer && item.state == "failed"))
            });
            if failed {
                let _ = room.route(*to, PeerMessage::Failed {
                    stream: transmission.stream,
                    request: *request,
                    message: "A conexão de mídia (ICE) falhou. Se a rede bloquear a conexão direta, configure TURN.".into(),
                });
            }
            let keep = !failed && room.members.iter().any(|member| member.id == *to)
                && status.broadcasts.iter().any(|item| {
                    item.id == transmission.stream && item.revision == transmission.revision
                });
            if !keep {
                removed.push(*transmission);
            }
            keep
        });
        for transmission in removed {
            self.remove_peer(transmission);
        }
    }

    /// The broadcast restarted: watch it again, straight from the
    /// broadcaster (the plan moves it to a friend again if it should).
    fn reconnect(
        &mut self,
        ctx: &egui::Context,
        watch: &mut WatchGrid,
        key: StreamKey,
        revision: u64,
    ) {
        self.resubscribe(ctx, watch, key, Some(revision), None);
    }

    /// Watches `key` again, from the broadcaster or through `via`.
    fn resubscribe(
        &mut self,
        ctx: &egui::Context,
        watch: &mut WatchGrid,
        key: StreamKey,
        revision: Option<u64>,
        via: Option<Forwarder>,
    ) {
        let Some(reception) = self.receptions.get(&key) else {
            return;
        };
        let (old, old_via) = (reception.request, reception.via);
        let revision = revision.unwrap_or(reception.revision);
        let request = Uuid::new_v4();
        self.unwatch(key, old, old_via);
        self.receptions.insert(
            key,
            Reception {
                request,
                since: Instant::now(),
                phase: WatchPhase::Waiting,
                revision,
                via,
            },
        );
        watch.reconnect_remote(old, request);
        if let Err(error) = self.relay(
            target(key, via),
            PeerMessage::Watch {
                stream: key.stream,
                request,
            },
        ) {
            self.fail_watch(ctx, watch, key, error.to_string());
        }
    }

    /// The media endpoint of member `member`, from its network report.
    fn media_of(&self, member: Uuid) -> Option<EndpointId> {
        let room = self.room.as_ref()?;
        room.members
            .iter()
            .find(|item| item.id == member)?
            .network
            .as_ref()?
            .media
    }

    fn nick_of(&self, member: Uuid) -> String {
        self.room
            .as_ref()
            .and_then(|room| room.members.iter().find(|item| item.id == member))
            .map_or_else(|| "?".to_owned(), |item| item.nick.clone())
    }

    /// Moves every broadcast this app watches to the way the plan says: to
    /// the friend it names, or back to the broadcaster.
    fn follow_plan(&mut self, ctx: &egui::Context, watch: &mut WatchGrid) {
        let Some(room) = &self.room else {
            return;
        };
        let Some(me) = self.media_of(room.id) else {
            return;
        };
        let now = Instant::now();
        self.forward_failures
            .retain(|_, (failures, until)| now < *until + forward_backoff(*failures) * 4);
        let mut moves = Vec::new();
        for (&key, reception) in &self.receptions {
            if reception.phase != WatchPhase::Watching {
                continue;
            }
            let Some(broadcaster) = self.media_of(key.owner) else {
                continue;
            };
            let want = match self.plan.via(&broadcaster, &me) {
                Via::Friend(friend) => Some(friend),
                Via::Straight | Via::Relay => None,
            };
            if reception.via.map(|via| via.media) == want {
                continue;
            }
            let via = match want {
                Some(media) => {
                    let blocked = self
                        .forward_failures
                        .get(&(key, media))
                        .is_some_and(|(_, until)| now < *until);
                    let member = room.members.iter().find(|member| {
                        member.network.as_ref().and_then(|report| report.media) == Some(media)
                    });
                    match member {
                        Some(member) if !blocked => Some(Forwarder {
                            member: member.id,
                            media,
                        }),
                        _ => {
                            self.planner
                                .refused(now, &Pair::new(broadcaster, me), &media);
                            continue;
                        }
                    }
                }
                None => None,
            };
            moves.push((key, via));
        }
        for (key, via) in moves {
            let owner = self.nick_of(key.owner);
            let text = match via {
                Some(via) => format!(
                    "Recebendo a transmissão de {owner} via {}",
                    self.nick_of(via.member)
                ),
                None => format!("Recebendo a transmissão de {owner} direto de novo"),
            };
            self.host.log.for_stream(key.stream).info("rede", text);
            self.resubscribe(ctx, watch, key, None, via);
        }
    }

    /// A broadcast received through a friend failed: keep away from that
    /// friend for a while and watch it straight again. `false` when it was
    /// not received through a friend.
    fn fall_back(
        &mut self,
        ctx: &egui::Context,
        watch: &mut WatchGrid,
        key: StreamKey,
        message: &str,
    ) -> bool {
        let Some(via) = self
            .receptions
            .get(&key)
            .and_then(|reception| reception.via)
        else {
            return false;
        };
        let now = Instant::now();
        let failures = self
            .forward_failures
            .get(&(key, via.media))
            .map_or(1, |(failures, _)| failures + 1);
        self.forward_failures.insert(
            (key, via.media),
            (failures, now + forward_backoff(failures)),
        );
        let me = self.room.as_ref().and_then(|room| self.media_of(room.id));
        if let (Some(broadcaster), Some(me)) = (self.media_of(key.owner), me) {
            self.planner
                .refused(now, &Pair::new(broadcaster, me), &via.media);
        }
        self.host.log.for_stream(key.stream).warn(
            "rede",
            format_args!(
                "O repasse de {} via {} falhou · {message} · voltando direto",
                self.nick_of(key.owner),
                self.nick_of(via.member),
            ),
        );
        self.resubscribe(ctx, watch, key, None, None);
        true
    }

    /// A friend asks this app to pass on `stream`, which it watches.
    fn forward_to(&mut self, from: Uuid, stream: Uuid, request: Uuid, watch: &WatchGrid) {
        if self.forwarding.contains_key(&(from, request)) {
            return;
        }
        let message = match self.start_forwarding(from, stream, request, watch) {
            Ok(code) => {
                let sent = self.relay(
                    from,
                    PeerMessage::Offer {
                        stream,
                        request,
                        code,
                    },
                );
                if sent.is_ok() {
                    self.host.log.for_stream(stream).info(
                        "rede",
                        format_args!("Repassando a transmissão para {}", self.nick_of(from)),
                    );
                } else {
                    self.forwarding.remove(&(from, request));
                }
                return;
            }
            Err(error) => error.to_string(),
        };
        self.host.log.for_stream(stream).info(
            "rede",
            format_args!("Repasse para {} recusado · {message}", self.nick_of(from)),
        );
        let _ = self.relay(
            from,
            PeerMessage::Failed {
                stream,
                request,
                message,
            },
        );
    }

    /// Checks that this app may pass `stream` on to `from` and starts the
    /// relay; the code is the offer for the friend.
    fn start_forwarding(
        &mut self,
        from: Uuid,
        stream: Uuid,
        request: Uuid,
        watch: &WatchGrid,
    ) -> Result<String> {
        ensure!(
            self.forward_streams,
            "Este amigo não repassa transmissões agora."
        );
        let (&key, reception) = self
            .receptions
            .iter()
            .find(|(key, reception)| {
                key.stream == stream
                    && reception.phase == WatchPhase::Watching
                    && reception.via.is_none()
            })
            .ok_or_else(|| anyhow!(refusal_text(Refusal::NotStraight)))?;
        let room = self
            .room
            .as_ref()
            .ok_or_else(|| anyhow!("Entre em uma sala primeiro."))?;
        let media = MediaEndpoint::current(room.is_lan())
            .ok_or_else(|| anyhow!("O ponto de mídia ainda não abriu."))?;
        let (Some(broadcaster), Some(viewer)) = (self.media_of(key.owner), self.media_of(from))
        else {
            return Err(anyhow!(refusal_text(Refusal::RelayedLeg)));
        };
        let pair = Pair::new(broadcaster, viewer);
        let serving: Vec<_> = self
            .forwarding
            .values()
            .map(|forwarded| forwarded.pair.clone())
            .collect();
        let now = Instant::now();
        let seen = self
            .report_seen
            .iter()
            .map(|(&id, &(_, at))| (id, at))
            .collect();
        network::planner_room(&room.members, &seen, now)
            .can_forward(&media.id(), &pair, &serving)
            .map_err(|refusal| anyhow!(refusal_text(refusal)))?;
        let subscriber = watch
            .subscriber(reception.request)
            .ok_or_else(|| anyhow!(refusal_text(Refusal::NotStraight)))?;
        let relay = subscriber.forward(media, self.host.log.clone())?;
        let offer = relay.create_invite(crate::media::MAX_PEERS)?;
        let owner = room.members.iter().find(|member| member.id == key.owner);
        let code = Signal {
            id: offer.token,
            kind: Kind::Offer,
            sdp: serde_json::to_string(&offer)?,
            lan: room.is_lan(),
            nick: owner.map(|member| member.nick.clone()),
            title: owner
                .and_then(|member| member.streams.iter().find(|item| item.id == stream))
                .map(|item| item.title.clone()),
        }
        .encode()?;
        self.forwarding.insert(
            (from, request),
            Forwarded {
                key,
                source: reception.request,
                pair,
                relay,
                token: offer.token,
            },
        );
        Ok(code)
    }

    /// Ends forwarding to friends that left or stopped watching, and every
    /// relay whose source this app no longer gets straight.
    fn prune_forwarding(&mut self) {
        let members: HashSet<Uuid> = self
            .room
            .as_ref()
            .map(|room| room.members.iter().map(|member| member.id).collect())
            .unwrap_or_default();
        let receptions = &self.receptions;
        let mut ended = Vec::new();
        self.forwarding.retain(|&(viewer, request), forwarded| {
            let source = receptions.get(&forwarded.key).is_some_and(|reception| {
                reception.request == forwarded.source
                    && reception.phase == WatchPhase::Watching
                    && reception.via.is_none()
            });
            let peer = forwarded
                .relay
                .peers_snapshot()
                .into_iter()
                .find(|peer| peer.token == forwarded.token);
            let connected = peer.as_ref().is_some_and(|peer| {
                !matches!(
                    peer.conn_state(),
                    ConnState::Failed | ConnState::Disconnected
                )
            });
            let keep = source && connected && members.contains(&viewer);
            if !keep {
                if let Some(peer) = peer {
                    forwarded.relay.remove_peer(peer.id);
                }
                ended.push((viewer, request, forwarded.key.stream, source));
            }
            keep
        });
        for (viewer, request, stream, source) in ended {
            self.host.log.for_stream(stream).info(
                "rede",
                format_args!("Repasse para {} encerrado", self.nick_of(viewer)),
            );
            if !source {
                let _ = self.relay(
                    viewer,
                    PeerMessage::Failed {
                        stream,
                        request,
                        message: "O amigo parou de receber a transmissão.".into(),
                    },
                );
            }
        }
    }

    fn live(&self) -> Vec<Live> {
        let Some(room) = &self.room else {
            return Vec::new();
        };
        room.members
            .iter()
            .filter(|member| member.id != room.id)
            .flat_map(|member| {
                member.streams.iter().map(|stream| Live {
                    key: StreamKey {
                        owner: member.id,
                        stream: stream.id,
                    },
                    nick: member.nick.clone(),
                    title: stream.title.clone(),
                    profile: member.profile.style.clone(),
                    revision: stream.revision,
                })
            })
            .collect()
    }

    fn relay(&self, to: Uuid, message: PeerMessage) -> Result<()> {
        self.room
            .as_ref()
            .ok_or_else(|| anyhow!("Entre em uma sala primeiro."))?
            .route(to, message)
    }

    fn watch_stream(&mut self, watch: &mut WatchGrid, key: StreamKey) -> Result<()> {
        let live = self
            .live()
            .into_iter()
            .find(|item| item.key == key)
            .ok_or_else(|| anyhow!("A transmissão já terminou."))?;
        if self
            .receptions
            .get(&key)
            .is_some_and(|previous| previous.phase != WatchPhase::Failed)
        {
            return Ok(());
        }
        ensure!(watch.can_join(), "Feche uma transmissão para abrir outra.");
        let request = Uuid::new_v4();
        self.relay(
            key.owner,
            PeerMessage::Watch {
                stream: key.stream,
                request,
            },
        )?;
        self.dismissed.remove(&key);
        self.receptions.insert(
            key,
            Reception {
                request,
                since: Instant::now(),
                phase: WatchPhase::Waiting,
                revision: live.revision,
                via: None,
            },
        );
        watch.start_remote(key, request);
        Ok(())
    }

    fn watch_event(&mut self, ctx: &egui::Context, watch: &mut WatchGrid, event: WatchEvent) {
        let tile = match &event {
            WatchEvent::Join { key } => {
                self.error = self
                    .watch_stream(watch, *key)
                    .err()
                    .map(|error| error.to_string());
                return;
            }
            WatchEvent::Answer { tile, .. }
            | WatchEvent::Left { tile, .. }
            | WatchEvent::Failed(tile) => *tile,
        };
        let Some((&key, reception)) = self
            .receptions
            .iter()
            .find(|(_, reception)| reception.request == tile)
        else {
            return;
        };
        let via = reception.via;
        match event {
            WatchEvent::Answer { code, .. } if reception.phase == WatchPhase::Negotiating => {
                match self.relay(
                    target(key, via),
                    PeerMessage::Answer {
                        stream: key.stream,
                        request: tile,
                        code,
                    },
                ) {
                    Ok(()) => {
                        if let Some(reception) = self.receptions.get_mut(&key) {
                            reception.phase = WatchPhase::Watching;
                        }
                    }
                    Err(error) => self.fail_watch(ctx, watch, key, error.to_string()),
                }
            }
            WatchEvent::Answer { .. } => {}
            WatchEvent::Left { retry, .. } => {
                self.receptions.remove(&key);
                self.unwatch(key, tile, via);
                self.dismissed.insert(key);
                if retry {
                    if let Err(error) = self.watch_stream(watch, key) {
                        self.error = Some(error.to_string());
                    }
                }
            }
            WatchEvent::Failed(_) => {
                if self.fall_back(ctx, watch, key, "a conexão de mídia caiu") {
                    return;
                }
                if let Some(reception) = self.receptions.get_mut(&key) {
                    reception.phase = WatchPhase::Failed;
                }
                self.unwatch(key, tile, via);
            }
            WatchEvent::Join { .. } => unreachable!(),
        }
    }

    fn unwatch(&self, key: StreamKey, request: Uuid, via: Option<Forwarder>) {
        let _ = self.relay(
            target(key, via),
            PeerMessage::Unwatch {
                stream: key.stream,
                request,
            },
        );
    }

    fn fail_watch(
        &mut self,
        ctx: &egui::Context,
        watch: &mut WatchGrid,
        key: StreamKey,
        message: String,
    ) {
        if self.fall_back(ctx, watch, key, &message) {
            return;
        }
        if let Some(reception) = self.receptions.get_mut(&key) {
            reception.phase = WatchPhase::Failed;
            let (request, via) = (reception.request, reception.via);
            self.host
                .log
                .for_stream(key.stream)
                .warn("recepção", &message);
            watch.fail_remote(ctx, request, message);
            self.unwatch(key, request, via);
        }
    }

    fn drop_transmission(&mut self, member: Uuid, request: Uuid) {
        if let Some(transmission) = self.transmissions.remove(&(member, request)) {
            self.remove_peer(transmission);
        }
    }

    fn remove_peer(&self, transmission: Transmission) {
        if let Some(id) = transmission.peer {
            let host = self.host.clone();
            self.runtime.spawn(remove(
                State(host),
                Json(Remove {
                    id,
                    stream: Some(transmission.stream),
                }),
            ));
        }
    }

    pub fn remove_viewer(&mut self, stream: Uuid, peer: Uuid) {
        if let Some((&(to, request), _)) = self
            .transmissions
            .iter()
            .find(|(_, item)| item.stream == stream && item.peer == Some(peer))
        {
            self.transmissions.remove(&(to, request));
            let _ = self.relay(
                to,
                PeerMessage::Failed {
                    stream,
                    request,
                    message: "O transmissor encerrou a conexão.".into(),
                },
            );
        }
        self.remove_peer(Transmission {
            stream,
            revision: 0,
            peer: Some(peer),
        });
    }

    fn peer_message(
        &mut self,
        ctx: &egui::Context,
        from: Uuid,
        message: PeerMessage,
        watch: &mut WatchGrid,
        nick: &str,
        status: &Status,
    ) {
        match message {
            PeerMessage::Watch { stream, request }
                if !status.broadcasts.iter().any(|item| item.id == stream)
                    && self.receptions.keys().any(|key| key.stream == stream) =>
            {
                self.forward_to(from, stream, request, watch);
            }
            PeerMessage::Watch { stream, request } => {
                if self
                    .transmissions
                    .iter()
                    .any(|(&(member, _), item)| member == from && item.stream == stream)
                {
                    return;
                }
                let count = self
                    .transmissions
                    .values()
                    .filter(|item| item.stream == stream)
                    .count();
                let revision = status
                    .broadcasts
                    .iter()
                    .find(|item| item.id == stream)
                    .map(|item| item.revision)
                    .filter(|_| count < crate::media::MAX_PEERS);
                let Some(revision) = revision else {
                    let _ = self.relay(
                        from,
                        PeerMessage::Failed {
                            stream,
                            request,
                            message: "Transmissão indisponível ou no limite de espectadores."
                                .into(),
                        },
                    );
                    return;
                };
                self.transmissions.insert(
                    (from, request),
                    Transmission {
                        stream,
                        revision,
                        peer: None,
                    },
                );
                let host = self.host.clone();
                self.submit(ctx, async move {
                    Task::Offered {
                        to: from,
                        request,
                        stream,
                        result: invite_stream(host, Some(stream))
                            .await
                            .map(|value| value.0)
                            .map_err(|error| error.0),
                    }
                });
            }
            PeerMessage::Offer {
                stream,
                request,
                code,
            } => {
                let Some((&key, reception)) =
                    self.receptions.iter_mut().find(|(key, reception)| {
                        key.stream == stream
                            && reception.request == request
                            && target(**key, reception.via) == from
                    })
                else {
                    return;
                };
                if reception.phase != WatchPhase::Waiting {
                    return;
                }
                match watch.accept_offer(ctx, request, &code, nick) {
                    Ok(()) => reception.phase = WatchPhase::Negotiating,
                    Err(error) => self.fail_watch(ctx, watch, key, error.to_string()),
                }
            }
            PeerMessage::Answer {
                stream,
                request,
                code,
            } if self.forwarding.contains_key(&(from, request)) => {
                let forwarded = &self.forwarding[&(from, request)];
                if forwarded.key.stream == stream
                    && let Ok(signal) = Signal::decode(&code, Kind::Answer)
                    && let Some(peer) = forwarded
                        .relay
                        .peers_snapshot()
                        .into_iter()
                        .find(|peer| peer.token == forwarded.token)
                {
                    *peer.nick.lock().unwrap() = signal.nick;
                }
            }
            PeerMessage::Answer {
                stream,
                request,
                code,
            } => {
                let Some(peer) = self
                    .transmissions
                    .get(&(from, request))
                    .filter(|item| item.stream == stream)
                    .and_then(|item| item.peer)
                else {
                    return;
                };
                let host = self.host.clone();
                self.submit(ctx, async move {
                    Task::Answered {
                        to: from,
                        request,
                        stream,
                        peer,
                        result: answer(
                            State(host),
                            Json(Answer {
                                id: peer,
                                code,
                                stream: Some(stream),
                            }),
                        )
                        .await
                        .map(|_| ())
                        .map_err(|error| error.0),
                    }
                });
            }
            PeerMessage::Unwatch { stream, request }
                if self
                    .forwarding
                    .get(&(from, request))
                    .is_some_and(|forwarded| forwarded.key.stream == stream) =>
            {
                if let Some(forwarded) = self.forwarding.remove(&(from, request))
                    && let Some(peer) = forwarded
                        .relay
                        .peers_snapshot()
                        .into_iter()
                        .find(|peer| peer.token == forwarded.token)
                {
                    forwarded.relay.remove_peer(peer.id);
                }
                self.host.log.for_stream(stream).info(
                    "rede",
                    format_args!("Repasse para {} encerrado", self.nick_of(from)),
                );
            }
            PeerMessage::Unwatch { stream, request } => {
                if self
                    .transmissions
                    .get(&(from, request))
                    .is_some_and(|item| item.stream == stream)
                {
                    self.drop_transmission(from, request);
                }
            }
            PeerMessage::Failed {
                stream,
                request,
                message,
            } => {
                let Some(key) = self
                    .receptions
                    .iter()
                    .find(|(key, item)| {
                        key.stream == stream
                            && item.request == request
                            && target(**key, item.via) == from
                    })
                    .map(|(key, _)| *key)
                else {
                    return;
                };
                if self
                    .receptions
                    .get(&key)
                    .is_some_and(|item| item.phase != WatchPhase::Failed)
                {
                    let message = message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(200)
                        .collect();
                    self.fail_watch(ctx, watch, key, message);
                }
            }
        }
    }

    fn task(&mut self, ctx: &egui::Context, current: bool, task: Task) {
        match task {
            Task::Opened(result, reopened) if current => {
                self.busy = false;
                self.opening = None;
                match result {
                    Ok(room) => {
                        self.reconnect = None;
                        self.reconnecting = None;
                        let bookmark = room.bookmark();
                        self.update_recent(|recent| {
                            recent.retain(|item| !item.same_room(&bookmark));
                            recent.insert(0, bookmark);
                            recent.truncate(RECENT_LIMIT);
                        });
                        self.room = Some(room);
                        self.reopened = reopened;
                        self.menu = None;
                        self.link.clear();
                    }
                    Err(error) => {
                        self.host.log.warn("sala", format_args!("{error:#}"));
                        if let Some((target, attempt)) = self.reconnecting.take()
                            && attempt < MAX_RECONNECT_ATTEMPTS
                        {
                            let wait_secs = (1u64 << attempt.min(5)).min(30);
                            let jitter_ms = (std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .subsec_nanos()
                                % 1500) as u64;
                            self.host.log.warn(
                                "sala",
                                format_args!(
                                    "Reconexão falhou · nova tentativa em {wait_secs}s (+{jitter_ms}ms jitter) ({attempt}/{MAX_RECONNECT_ATTEMPTS})"
                                ),
                            );
                            self.reconnect = Some(ReconnectState {
                                target,
                                attempt,
                                next_at: Instant::now()
                                    + Duration::from_secs(wait_secs)
                                    + Duration::from_millis(jitter_ms),
                            });
                            self.error = Some(format!(
                                "Conexão com a sala perdida · tentando novamente em {wait_secs}s..."
                            ));
                        } else {
                            self.error = Some(error.to_string());
                        }
                    }
                }
                ctx.request_repaint();
            }
            Task::Closed if current => self.busy = false,
            Task::Keyword(result) if current => {
                self.keyword_busy = false;
                match result {
                    Ok(keyword) => {
                        self.error = None;
                        ctx.copy_text(keyword);
                    }
                    Err(error) => {
                        self.host.log.warn(
                            "diretório",
                            format_args!("Falha ao gerar palavra-chave Nostr: {error:#}"),
                        );
                        if let Some(room) = &self.room
                            && let Ok(link) = room.invite_link()
                        {
                            ctx.copy_text(link);
                            self.error = Some(format!(
                                "Palavra-chave indisponível ({error}); link direto copiado."
                            ));
                        } else {
                            self.error = Some(error.to_string());
                        }
                    }
                }
            }
            Task::Offered {
                to,
                request,
                stream,
                result,
            } => {
                let pending = current
                    && self
                        .transmissions
                        .get(&(to, request))
                        .is_some_and(|item| item.stream == stream && item.peer.is_none());
                if !pending {
                    if let Ok(invitation) = result {
                        self.remove_peer(Transmission {
                            stream,
                            revision: 0,
                            peer: Some(invitation.id),
                        });
                    }
                    return;
                }
                match result {
                    Ok(invitation) => {
                        let sent = self.relay(
                            to,
                            PeerMessage::Offer {
                                stream,
                                request,
                                code: invitation.code,
                            },
                        );
                        if sent.is_ok() {
                            if let Some(transmission) = self.transmissions.get_mut(&(to, request)) {
                                transmission.peer = Some(invitation.id);
                            }
                        } else {
                            self.transmissions.remove(&(to, request));
                            self.remove_peer(Transmission {
                                stream,
                                revision: 0,
                                peer: Some(invitation.id),
                            });
                        }
                    }
                    Err(error) => {
                        self.host.log.for_stream(stream).warn(
                            "sala",
                            format_args!("Falha ao preparar o espectador · {error:#}"),
                        );
                        self.transmissions.remove(&(to, request));
                        let _ = self.relay(
                            to,
                            PeerMessage::Failed {
                                stream,
                                request,
                                message: "Não foi possível preparar a captura para um espectador."
                                    .into(),
                            },
                        );
                    }
                }
            }
            Task::Answered {
                to,
                request,
                stream,
                peer,
                result: Err(error),
            } if current => {
                if self
                    .transmissions
                    .get(&(to, request))
                    .is_some_and(|item| item.peer == Some(peer))
                {
                    self.host.log.for_stream(stream).warn(
                        "sala",
                        format_args!("Falha ao conectar o espectador · {error:#}"),
                    );
                    self.drop_transmission(to, request);
                    let _ = self.relay(
                        to,
                        PeerMessage::Failed {
                            stream,
                            request,
                            message: "A negociação da transmissão falhou.".into(),
                        },
                    );
                }
            }
            _ => {}
        }
    }

    pub fn header(&mut self, ui: &mut egui::Ui, participants_available: bool) -> bool {
        let Some(room) = &self.room else {
            return false;
        };
        let mut leave = false;
        ui.horizontal(|ui| {
            leave = icon(ui, Icon::Back, "Sair da sala", false).clicked();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let trigger = ui
                    .add_enabled_ui(participants_available, |ui| {
                        icon(
                            ui,
                            Icon::Participants,
                            "Participantes da sala",
                            self.participants_open,
                        )
                    })
                    .inner;
                if !participants_available {
                    self.participants_open = false;
                }
                if trigger.clicked() {
                    self.participants_open = !self.participants_open;
                }
                if self.participants_open {
                    let anchor = trigger.rect.right_bottom() + Vec2::new(0.0, 5.0);
                    let available = (ui.ctx().screen_rect().bottom() - anchor.y - 66.0).max(65.0);
                    let list_height = (room.members.len() as f32 * 58.0 + 6.0)
                        .clamp(232.0, 530.0)
                        .min(available);
                    egui::Area::new(egui::Id::new("room-participants"))
                        .order(egui::Order::Foreground)
                        .pivot(egui::Align2::RIGHT_TOP)
                        .fixed_pos(anchor)
                        .default_height(list_height + 52.0)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::popup(ui.style()).show(ui, |ui| {
                                ui.set_width(308.0);
                                ui.set_min_height(list_height + 36.0);
                                ui.style_mut().interaction.selectable_labels = false;
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "Participantes ({})",
                                            room.members.len()
                                        ))
                                        .heading(),
                                    )
                                    .selectable(false),
                                );
                                ui.separator();
                                self.avatars.retain(|id, _| {
                                    room.members.iter().any(|member| member.id == *id)
                                });
                                self.animated_avatars.retain(|id, cached| {
                                    room.members.iter().any(|member| {
                                        member.id == *id
                                            && member.profile.images == Some(cached.version)
                                            && member.profile.animated_avatar
                                    })
                                });
                                egui::ScrollArea::vertical()
                                    .max_height(list_height)
                                    .min_scrolled_height(list_height)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        let my_paths = self
                                            .network_sent
                                            .as_ref()
                                            .map_or(&[][..], |(report, _)| &report.paths[..]);
                                        let nicks: HashMap<iroh::EndpointId, &str> = room
                                            .members
                                            .iter()
                                            .filter_map(|member| {
                                                Some((
                                                    member.network.as_ref()?.media?,
                                                    member.nick.as_str(),
                                                ))
                                            })
                                            .collect();
                                        let mut members: Vec<_> = room.members.iter().collect();
                                        members.sort_by_cached_key(|member| {
                                            (member.id != room.id, member.nick.to_lowercase())
                                        });
                                        for member in members {
                                            let (rect, row) = ui.allocate_exact_size(
                                                Vec2::new(ui.available_width(), 51.0),
                                                egui::Sense::click(),
                                            );
                                            if !ui.is_rect_visible(rect) {
                                                continue;
                                            }
                                            let thumbnail = member.profile.avatar_bytes();
                                            let mut photo = thumbnail.as_deref();
                                            if member.profile.animated_avatar {
                                                if member.id == room.id {
                                                    photo =
                                                        self.profile.avatar.as_deref().or(photo);
                                                } else if let Some(version) = member.profile.images
                                                {
                                                    let retry = self
                                                        .animated_avatars
                                                        .get(&member.id)
                                                        .is_none_or(|avatar| {
                                                            avatar.bytes.is_none()
                                                                && avatar.requested.elapsed()
                                                                    > Duration::from_secs(4)
                                                        });
                                                    if retry && room.request_profile(member.id) {
                                                        self.animated_avatars.insert(
                                                            member.id,
                                                            AnimatedAvatar {
                                                                version,
                                                                requested: Instant::now(),
                                                                bytes: None,
                                                            },
                                                        );
                                                    }
                                                    photo = self
                                                        .animated_avatars
                                                        .get(&member.id)
                                                        .and_then(|avatar| avatar.bytes.as_deref())
                                                        .or(photo);
                                                }
                                            }
                                            let style = &member.profile.style;
                                            profile_ui::nameplate(
                                                ui,
                                                rect,
                                                style.nameplate,
                                                row.hovered(),
                                            );
                                            let content = profile_ui::nameplate_content(
                                                rect,
                                                style.nameplate,
                                            );
                                            let mut child = ui.new_child(
                                                egui::UiBuilder::new().max_rect(content).layout(
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                ),
                                            );
                                            child.set_clip_rect(ui.clip_rect().intersect(content));
                                            avatar::show(
                                                &mut child,
                                                photo,
                                                self.avatars.entry(member.id).or_default(),
                                                34.0,
                                                style.avatar_frame,
                                                egui::Sense::hover(),
                                            );
                                            child.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 1.0;
                                                profile_ui::plate_nick(
                                                    ui,
                                                    style,
                                                    &member.nick,
                                                    if member.id == room.id {
                                                        "  · Você"
                                                    } else {
                                                        ""
                                                    },
                                                    14.0,
                                                    egui::Sense::hover(),
                                                );
                                                if !style.status.is_empty() {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&style.status)
                                                                .size(11.0)
                                                                .color(
                                                                    if style.nameplate
                                                                        == Nameplate::Default
                                                                    {
                                                                        palette(ui.ctx()).subtext
                                                                    } else {
                                                                        egui::Color32::from_rgb(
                                                                            221, 212, 209,
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .truncate()
                                                        .selectable(false),
                                                    );
                                                }
                                            });
                                            let route = (member.id != room.id)
                                                .then(|| member.network.as_ref()?.media)
                                                .flatten()
                                                .and_then(|media| {
                                                    my_paths.iter().find(|path| path.to == media)
                                                });
                                            if let Some(path) = route {
                                                child.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| route_label(ui, path),
                                                );
                                            }
                                            let row = match &member.network {
                                                Some(report) if member.id != room.id => row
                                                    .on_hover_ui(|ui| {
                                                        network_tooltip(ui, report, &nicks)
                                                    }),
                                                _ => row,
                                            };
                                            if row.clicked() {
                                                self.profile_card = ProfileCard {
                                                    member: Some(member.id),
                                                    ..Default::default()
                                                };
                                            }
                                        }
                                    });
                            });
                        });
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&room.title)
                                .strong()
                                .color(palette(ui.ctx()).accent),
                        )
                        .truncate()
                        .selectable(false),
                    );
                });
            });
        });
        self.show_error(ui);
        leave
    }

    pub fn mini_profile(&mut self, ctx: &egui::Context) {
        let (Some(room), Some(id)) = (&self.room, self.profile_card.member) else {
            return;
        };
        let Some(member) = room.members.iter().find(|member| member.id == id) else {
            self.profile_card = ProfileCard::default();
            return;
        };
        let card = &mut self.profile_card;
        let version = member.profile.images;
        let local = id == room.id;
        let images = if local {
            None
        } else if let Some(version) = version {
            if card
                .assets
                .as_ref()
                .is_none_or(|assets| assets.version != version)
                && card.requested.is_none_or(|(current, time)| {
                    current != version || time.elapsed() >= Duration::from_secs(3)
                })
                && room.request_profile(id)
            {
                card.requested = Some((version, Instant::now()));
            }
            card.assets
                .as_ref()
                .filter(|assets| assets.version == version)
        } else {
            None
        };
        let (full_photo, banner) = if local {
            (
                self.profile.avatar.as_deref(),
                self.profile.banner.as_deref(),
            )
        } else {
            (
                images.and_then(|assets| assets.avatar.as_deref()),
                images.and_then(|assets| assets.banner.as_deref()),
            )
        };
        let thumbnail = full_photo
            .is_none()
            .then(|| member.profile.avatar_bytes())
            .flatten();
        let photo = full_photo.or(thumbnail.as_deref());
        let style = &member.profile.style;
        let colors = palette(ctx);
        let [body, hero] = profile_ui::card_tints(style, &colors);
        let mut open = true;
        let width = 338.0_f32.min((ctx.screen_rect().width() - 358.0).max(252.0));
        egui::Window::new("Perfil")
            .id(egui::Id::new("room-member-profile"))
            .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-334.0, 78.0))
            .frame(egui::Frame::window(&ctx.style()).fill(body).inner_margin(0))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_width(width);
                let (header, _) =
                    ui.allocate_exact_size(Vec2::new(width, 157.0), egui::Sense::hover());
                let backdrop = egui::Rect::from_min_size(header.min, Vec2::new(width, 116.0));
                ui.painter().rect_filled(backdrop, 13.0, hero);
                if let Some(texture) = card.banner.texture(ui, banner)
                    && let Some(size) = card.banner.current_size()
                {
                    super::identity_art::cover(ui.painter(), backdrop, 13.0, texture, size, 0.5);
                }
                let close_bounds = egui::Rect::from_min_size(
                    backdrop.right_top() + egui::vec2(-38.0, 8.0),
                    Vec2::splat(30.0),
                );
                ui.painter()
                    .rect_filled(close_bounds, 9.0, egui::Color32::from_black_alpha(165));
                let mut close_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("profile-close")
                        .max_rect(close_bounds),
                );
                if super::style::icon_tinted(
                    &mut close_ui,
                    Icon::Close,
                    "Fechar perfil",
                    egui::Color32::WHITE,
                )
                .clicked()
                {
                    open = false;
                }
                let portrait = egui::Rect::from_min_size(
                    header.min + egui::vec2(14.0, 86.0),
                    Vec2::splat(66.0),
                );
                ui.painter().circle_filled(portrait.center(), 35.0, body);
                let mut picture_ui = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt("portrait")
                        .max_rect(portrait),
                );
                let picture = avatar::show(
                    &mut picture_ui,
                    photo,
                    &mut card.avatar,
                    66.0,
                    style.avatar_frame,
                    if photo.is_some() {
                        egui::Sense::click()
                    } else {
                        egui::Sense::hover()
                    },
                );
                if photo.is_some() && picture.on_hover_text("Ampliar foto").clicked() {
                    card.enlarged = true;
                }
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 14,
                        right: 14,
                        top: 1,
                        bottom: 13,
                    })
                    .show(ui, |ui| {
                        ui.set_width(width - 28.0);
                        ui.spacing_mut().item_spacing.y = 9.0;
                        profile_ui::nick(ui, style, &member.nick, "", 20.0, egui::Sense::hover());
                        if !style.pronouns.is_empty() {
                            ui.weak(&style.pronouns);
                        }
                        if !style.status.is_empty() {
                            ui.add(
                                egui::Label::new(RichText::new(&style.status).color(colors.accent))
                                    .wrap()
                                    .selectable(false),
                            );
                        }
                        let hidden = style.hidden_badges;
                        let [ambassador, pioneer] = room.recognized_badges(member);
                        let special = profile_ui::SpecialBadges {
                            owner: member.owner && !hidden.owner,
                            creator: !hidden.creator && room.is_project_creator(member),
                            ambassador: ambassador && !hidden.ambassador,
                            pioneer: pioneer && !hidden.pioneer,
                            age: member.profile.age.filter(|_| !hidden.age),
                            faction: style.faction.filter(|_| !hidden.faction),
                        };
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            profile_ui::badges(ui, hidden.apply(member.profile.badges), special);
                        });
                        if !style.bio.is_empty() {
                            ui.separator();
                            ui.add(egui::Label::new(&style.bio).wrap().selectable(false));
                        }
                        if let Some(date) = style.member_since {
                            ui.separator();
                            ui.weak(format!(
                                "Membro do Janjinha desde {}",
                                date.format("%d/%m/%Y")
                            ));
                        }
                    });
            });
        if card.enlarged && photo.is_some() {
            let preview =
                egui::Modal::new(egui::Id::new(("larger-profile-photo", id))).show(ctx, |ui| {
                    ui.heading("Foto de perfil");
                    let side = ctx
                        .screen_rect()
                        .height()
                        .min(ctx.screen_rect().width())
                        .min(608.0)
                        - 60.0;
                    if let Some(texture) = card.preview.texture(ui, full_photo) {
                        let native = card.preview.current_size().map_or(side, |[width, height]| {
                            width.min(height) as f32 / ctx.pixels_per_point()
                        });
                        ui.image((texture, Vec2::splat(side.min(native).max(1.0))));
                    } else if !local && images.is_none() && version.is_some() {
                        ui.spinner();
                        ui.label("Carregando a foto original…");
                    } else {
                        ui.label("Este perfil só disponibilizou uma miniatura.");
                    }
                    ui.button("Fechar").clicked()
                });
            if preview.inner || preview.should_close() {
                card.enlarged = false;
            }
        }
        if !open {
            self.profile_card = ProfileCard::default();
        }
    }

    fn show_error(&mut self, ui: &mut egui::Ui) {
        if let Some(error) = self.error.clone() {
            ui.colored_label(ui.visuals().error_fg_color, error);
            if ui.small_button("Dispensar aviso").clicked() {
                self.error = None;
            }
        }
    }

    pub fn menu(&mut self, ui: &mut egui::Ui, nick: &str) {
        let ctx = ui.ctx().clone();
        egui::ScrollArea::vertical()
            .id_salt("room-menu")
            .show(ui, |ui| {
                let width = ui.available_width().min(390.0);
                ui.add_space(0.15 * ui.available_height());
                ui.vertical_centered(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(width, 0.0),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            ui.set_width(width);
                            if self.busy {
                                ui.horizontal(|ui| {
                                    ui.spinner();
                                    ui.label(if self.opening.is_some() {
                                        "Conectando à sala…"
                                    } else {
                                        "Encerrando conexão…"
                                    });
                                    if self.opening.is_some()
                                        && ui.small_button("Cancelar").clicked()
                                    {
                                        self.cancel_open();
                                    }
                                });
                            } else if let Some(owned) = self.menu {
                                self.room_options(ui, &ctx, nick, owned);
                            } else {
                                if ui
                                    .add_sized([width, 44.0], primary_button(ui, "Criar sala"))
                                    .clicked()
                                {
                                    self.menu = Some(true);
                                }
                                ui.add_space(6.0);
                                if ui
                                    .add_sized(
                                        [width, 44.0],
                                        egui::Button::new("Entrar em uma sala"),
                                    )
                                    .clicked()
                                {
                                    self.menu = Some(false);
                                }
                            }
                            self.show_error(ui);
                        },
                    );
                });
            });
    }

    fn room_options(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, nick: &str, owned: bool) {
        if ui.button("Voltar").clicked() {
            self.menu = None;
            self.confirm_clear = false;
            return;
        }
        ui.heading(if owned {
            "Criar sala"
        } else {
            "Entrar em uma sala"
        });
        ui.add_space(8.0);
        let action = if owned {
            ui.add(
                egui::TextEdit::singleline(&mut self.title)
                    .desired_width(f32::INFINITY)
                    .char_limit(48)
                    .hint_text("Nome da sala (opcional)"),
            );
            ui.add(primary_button(ui, "Criar uma nova sala"))
                .clicked()
                .then(|| RoomAction::Open(RoomTarget::Create(self.title.clone())))
        } else {
            code_edit(
                ui,
                "room-invite",
                &mut self.link,
                "Cole o link ou a palavra-chave",
            );
            ui.add_enabled(
                !self.link.trim().is_empty(),
                primary_button(ui, "Entrar com convite"),
            )
            .clicked()
            .then(|| RoomAction::Open(RoomTarget::Invite(self.link.clone())))
        };
        match action.or_else(|| self.recent_list(ui, owned)) {
            Some(RoomAction::Open(target)) => self.open_room(ctx, nick, target),
            Some(RoomAction::Forget(index)) => {
                self.update_recent(|recent| {
                    recent.remove(index);
                });
                self.confirm_clear = false;
            }
            Some(RoomAction::Clear(owned)) => {
                self.update_recent(|recent| recent.retain(|entry| entry.owned() != owned));
                self.confirm_clear = false;
            }
            None => {}
        }
    }

    fn recent_list(&mut self, ui: &mut egui::Ui, owned: bool) -> Option<RoomAction> {
        let mut recent = self
            .recent
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.owned() == owned)
            .peekable();
        if recent.peek().is_none() {
            return None;
        }
        let mut action = None;
        ui.add_space(14.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(if owned {
                    "Minhas salas recentes"
                } else {
                    "Salas visitadas"
                })
                .strong(),
            );
            if ui.small_button("Limpar histórico").clicked() {
                self.confirm_clear = !self.confirm_clear;
            }
        });
        if self.confirm_clear && ui.small_button("Confirmar exclusão desta lista").clicked() {
            action = Some(RoomAction::Clear(owned));
        }
        for (index, entry) in recent {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .small_button(if owned { "Reabrir" } else { "Entrar" })
                        .clicked()
                    {
                        action = Some(RoomAction::Open(RoomTarget::Recent(entry.clone())));
                    }
                    if icon(ui, Icon::Close, "Excluir do histórico", false).clicked() {
                        action = Some(RoomAction::Forget(index));
                    }
                    ui.add(egui::Label::new(&entry.title).truncate())
                        .on_hover_text(&entry.title);
                });
            });
        }
        action
    }

    pub fn header_notice(&mut self, ui: &mut egui::Ui) {
        self.show_error(ui);
    }

    pub fn show_active_error(&mut self, ctx: &egui::Context) {
        if self.error.is_none() {
            return;
        }
        egui::TopBottomPanel::bottom("room-error").show(ctx, |ui| {
            self.show_error(ui);
        });
    }

    pub fn copy_keyword(&mut self, ctx: &egui::Context) -> bool {
        let Some(room) = self.room.as_ref() else {
            return false;
        };
        if self.keyword_busy {
            return false;
        }
        if room.is_lan() {
            self.error = Some("Em LAN, use o link completo da sala.".into());
            return false;
        }
        let link = match room.invite_link() {
            Ok(link) => link,
            Err(error) => {
                self.error = Some(error.to_string());
                return false;
            }
        };
        self.error = None;
        self.keyword_busy = true;
        self.submit(ctx, async move {
            Task::Keyword(
                tokio::task::spawn_blocking(move || crate::directory::create_invite(&link))
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result),
            )
        });
        true
    }

    pub fn copy_invite(&mut self, ctx: &egui::Context) -> bool {
        let Some(room) = &self.room else {
            return false;
        };
        match room.invite_link() {
            Ok(link) => {
                self.error = None;
                ctx.copy_text(link);
                true
            }
            Err(error) => {
                self.error = Some(error.to_string());
                false
            }
        }
    }
}

/// The member a reception's messages go to: the friend forwarding it, or
/// the broadcaster.
fn target(key: StreamKey, via: Option<Forwarder>) -> Uuid {
    via.map_or(key.owner, |via| via.member)
}

/// Why a friend does not forward, as the viewer's log shows it.
fn refusal_text(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::NotAThirdFriend => "Pedido de repasse inválido.",
        Refusal::NotForwarding => "Este amigo não repassa transmissões agora.",
        Refusal::RelayedLeg => "Este amigo não tem conexão direta com as duas pontas.",
        Refusal::NotStraight => "Este amigo não recebe essa transmissão direto.",
        Refusal::NoCopyLeft => "Este amigo já repassa o máximo de cópias.",
        Refusal::NotEnoughUpload => "Falta upload a este amigo para mais uma cópia.",
    }
}

/// What this app's encoders put out, summed; `None` when not broadcasting.
fn broadcast_kbps(status: &Status) -> Option<u32> {
    let rates: Vec<u32> = status
        .broadcasts
        .iter()
        .filter_map(|broadcast| broadcast.metrics.as_ref())
        .map(|sample| sample.video_kbps)
        .collect();
    (!rates.is_empty()).then(|| rates.iter().sum())
}

/// Every broadcaster this app watches, by media endpoint, with what
/// arrives from it.
fn watching_report(
    receptions: &HashMap<StreamKey, Reception>,
    members: &[Member],
    watch: &WatchGrid,
) -> Vec<WatchReport> {
    let mut watching: Vec<WatchReport> = Vec::new();
    for (key, reception) in receptions {
        if reception.phase == WatchPhase::Failed {
            continue;
        }
        let Some(broadcaster) = members
            .iter()
            .find(|member| member.id == key.owner)
            .and_then(|member| member.network.as_ref()?.media)
        else {
            continue;
        };
        let rate = watch.received_kbps(reception.request).unwrap_or(0);
        match watching
            .iter_mut()
            .find(|known| known.broadcaster == broadcaster)
        {
            Some(known) => known.rate_kbps += rate,
            None => watching.push(WatchReport {
                broadcaster,
                rate_kbps: rate,
                forwarder: reception.via.map(|via| via.media),
            }),
        }
    }
    watching.sort_by(|a, b| a.broadcaster.cmp(&b.broadcaster));
    watching
}

/// The forwarding plan as one log line; `None` when nobody needs one.
/// The nick of the member whose media endpoint is `id`.
fn endpoint_nick<'a>(members: &'a [Member], id: &EndpointId) -> &'a str {
    members
        .iter()
        .find(|member| member.network.as_ref().and_then(|report| report.media) == Some(*id))
        .map_or("?", |member| member.nick.as_str())
}

fn plan_text(plan: &Plan<EndpointId>, members: &[Member]) -> Option<String> {
    let nick = |id: &EndpointId| endpoint_nick(members, id);
    let parts: Vec<String> = plan
        .detours
        .iter()
        .map(|(pair, detour)| {
            let route = match &detour.forwarder {
                Some(forwarder) => format!("via {}", nick(forwarder)),
                None => "relay (nenhum amigo pode repassar)".to_owned(),
            };
            let draining = detour
                .draining
                .as_ref()
                .map_or_else(String::new, |(old, _)| {
                    format!(" (saindo de {})", nick(old))
                });
            format!(
                "{}→{} {route}{draining}",
                nick(&pair.broadcaster),
                nick(&pair.viewer)
            )
        })
        .collect();
    (!parts.is_empty()).then(|| format!("Encaminhamento · {}", parts.join(" · ")))
}

/// How this app's media reaches a friend, at the end of their row.
fn route_label(ui: &mut egui::Ui, path: &PathReport) {
    let color = if path.route == Route::Relay {
        ui.visuals().warn_fg_color
    } else {
        palette(ui.ctx()).subtext
    };
    ui.add(
        egui::Label::new(
            RichText::new(network::route_text(path.route, path.rtt_ms))
                .size(11.0)
                .color(color),
        )
        .selectable(false),
    );
}

/// A friend's network verdict and the routes their media takes to others.
fn network_tooltip(
    ui: &mut egui::Ui,
    report: &NetworkReport,
    nicks: &HashMap<iroh::EndpointId, &str>,
) {
    match &report.verdict {
        Some(verdict) => ui.label(network::verdict_text(verdict)),
        None => ui.weak("Rede não verificada"),
    };
    for path in &report.paths {
        if let Some(nick) = nicks.get(&path.to) {
            ui.label(format!(
                "→ {nick}: {}",
                network::route_text(path.route, path.rtt_ms)
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, diagnostics::Diagnostics, make_host, room::Member};

    #[tokio::test]
    async fn participants_panel_shows_both_rows_over_the_stream_grid() -> Result<()> {
        let log = Diagnostics::default();
        let host = make_host(
            Options {
                lan: true,
                test_pattern: true,
                no_browser: false,
                room_invite: None,
                bench: None,
            },
            String::new(),
            Default::default(),
            log.clone(),
        );
        let mut rooms = Rooms::new(host, Handle::current());
        let mut room = Room::create("Sala de teste".into(), "Lia Teste".into(), true, log).await?;
        room.members = [
            (room.id, "Lia Teste", true),
            (Uuid::new_v4(), "Caio Teste", false),
        ]
        .into_iter()
        .map(|(id, nick, owner)| Member {
            id,
            nick: nick.into(),
            owner,
            file_contact: None,
            network: None,
            profile: RoomProfile {
                style: Profile {
                    nameplate: Nameplate::Aurora,
                    ..Profile::default()
                },
                ..RoomProfile::default()
            },
            streams: vec![],
        })
        .collect();
        rooms.room = Some(room);
        rooms.participants_open = true;

        let ctx = egui::Context::default();
        super::super::style::install(&ctx, crate::preferences::Theme::default());
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1177.0, 710.0),
            )),
            ..Default::default()
        };
        let mut output = egui::FullOutput::default();
        for _ in 0..3 {
            output = ctx.run(input(), |ctx| {
                egui::TopBottomPanel::top("room-header").show(ctx, |ui| {
                    rooms.header(ui, true);
                });
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.painter()
                        .rect_filled(ui.max_rect(), 10.0, egui::Color32::BLACK);
                });
            });
        }
        let panel = ctx
            .memory(|memory| memory.area_rect(egui::Id::new("room-participants")))
            .expect("Painel de participantes ausente");
        assert!(panel.height() >= 250.0, "{panel:?}");
        for name in ["Lia Teste", "Caio Teste"] {
            let row =
                output
                    .shapes
                    .iter()
                    .find_map(
                        |egui::epaint::ClippedShape { clip_rect, shape }| match shape {
                            egui::Shape::Text(text) if text.galley.text() == name => {
                                Some((clip_rect, text))
                            }
                            _ => None,
                        },
                    );
            let (clip_rect, text) = row.unwrap_or_else(|| panic!("Linha de {name} ausente"));
            assert!(
                clip_rect.contains_rect(text.visual_bounding_rect()),
                "{name}: {clip_rect:?}, {text:?}"
            );
            assert!(panel.contains_rect(text.visual_bounding_rect()));
        }
        let member = rooms.room.as_ref().unwrap().members[1].id;
        rooms.profile_card = ProfileCard {
            member: Some(member),
            ..Default::default()
        };
        for _ in 0..3 {
            output = ctx.run(input(), |ctx| rooms.mini_profile(ctx));
        }
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Caio Teste")
        }), "Parte visível do mini perfil ausente");
        rooms.room.take().unwrap().close().await;
        Ok(())
    }
}
