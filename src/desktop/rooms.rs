use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, ensure};
use axum::{Json, extract::State};
use eframe::egui::{self, RichText, Vec2};
use tokio::{runtime::Handle, task::AbortHandle};
use uuid::Uuid;

use crate::{
    Answer, Host, Invitation, Remove, Status, answer, invite_stream,
    preferences::{read_config, write_config},
    quality::{ViewQuality, ViewSource},
    remove,
    room::{LiveStream, PeerMessage, RecentRoom, Room, RoomEvent, StreamKey},
    stop,
};

use super::{
    code_edit,
    cues::{Cue, Cues},
    party::Party,
    primary_button,
    style::{Icon, icon, palette, popup},
    watch::{WatchEvent, WatchGrid},
};

const WATCH_TIMEOUT: Duration = Duration::from_secs(45);
const RECENT_LIMIT: usize = 12;
const RECENT_FILE: &str = "salas.json";

pub(super) struct Live {
    pub key: StreamKey,
    pub name: String,
    pub video: Option<ViewSource>,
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
    quality: ViewQuality,
    revision: u64,
}

#[derive(Clone, Copy)]
struct Transmission {
    stream: Uuid,
    revision: u64,
    peer: Option<Uuid>,
}

enum Task {
    Opened(Result<Room>),
    Closed,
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
    Leave,
    Cancel,
    Forget(usize),
    Clear,
}

enum RoomTarget {
    Create(String),
    Invite(String),
    Recent(RecentRoom),
}

pub struct Rooms {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<(Uuid, Task)>,
    rx: mpsc::Receiver<(Uuid, Task)>,
    generation: Uuid,
    room: Option<Room>,
    party: Party,
    recent: Vec<RecentRoom>,
    cues: Cues,
    heard_viewers: HashMap<(Uuid, Uuid), Instant>,
    receptions: HashMap<StreamKey, Reception>,
    transmissions: HashMap<(Uuid, Uuid), Transmission>,
    dismissed: HashSet<StreamKey>,
    pub open: bool,
    busy: bool,
    opening: Option<AbortHandle>,
    confirm_clear: bool,
    title: String,
    link: String,
    error: Option<String>,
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
            party: Party::default(),
            recent,
            cues,
            heard_viewers: HashMap::new(),
            receptions: HashMap::new(),
            transmissions: HashMap::new(),
            dismissed: HashSet::new(),
            open: true,
            busy: false,
            opening: None,
            confirm_clear: false,
            title: String::new(),
            link: String::new(),
            error: None,
        }
    }

    pub fn active(&self) -> bool {
        self.room.is_some()
    }

    pub fn media_open(&self) -> bool {
        self.party.open()
    }

    pub fn toggle_media(&mut self) {
        self.party.toggle();
    }

    pub fn media_window(&mut self, ctx: &egui::Context) {
        self.party.show(ctx, self.room.as_ref(), &self.runtime);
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
        self.open = true;
        self.busy = true;
        self.error = None;
        self.confirm_clear = false;
        let nick = nick.to_owned();
        let lan = self.host.options.lan;
        let log = self.host.log.clone();
        self.opening = Some(self.submit(ctx, async move {
            Task::Opened(match target {
                RoomTarget::Create(title) => Room::create(title, nick, lan, log).await,
                RoomTarget::Invite(link) => Room::join(link, nick, lan, log).await,
                RoomTarget::Recent(room) => Room::reopen(room, nick, lan, log).await,
            })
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

    fn save_recent(&mut self, recent: Vec<RecentRoom>) {
        match write_config(RECENT_FILE, &recent) {
            Ok(()) => {
                self.recent = recent;
                self.error = None;
            }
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

    fn close_room(&mut self, ctx: &egui::Context, watch: &mut WatchGrid) {
        let room = self.room.take();
        self.party.close_room();
        if let Some(room) = room.as_ref().filter(|room| room.creator) {
            let bookmark = room.bookmark();
            let mut recent = self.recent.clone();
            if let Some(saved) = recent.iter_mut().find(|saved| saved.same_room(&bookmark)) {
                *saved = bookmark;
                self.save_recent(recent);
            }
        }
        watch.sync_catalogue(ctx, &[]);
        self.receptions.clear();
        self.transmissions.clear();
        self.heard_viewers.clear();
        self.dismissed.clear();
        self.generation = Uuid::new_v4();
        self.open = true;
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
        nick: &str,
        auto_watch: bool,
        room_sounds: bool,
    ) {
        self.prune_transmissions(status);
        while let Ok((generation, task)) = self.rx.try_recv() {
            self.task(ctx, generation == self.generation, task);
        }
        let Some(room) = &mut self.room else {
            watch.take_events();
            return;
        };
        room.publish(
            status
                .broadcasts
                .iter()
                .map(|stream| LiveStream {
                    id: stream.id,
                    title: stream.title.clone(),
                    revision: stream.revision,
                    video: Some(ViewSource {
                        width: stream.preset.width,
                        height: stream.preset.height,
                        fps: stream.preset.fps,
                    }),
                })
                .collect(),
            nick,
        );
        let mut events = Vec::new();
        while let Some(event) = room.event() {
            events.push(event);
        }
        for event in events {
            match event {
                RoomEvent::State { members, video, .. } => {
                    self.party.update(video);
                    if let Some(room) = &mut self.room {
                        if room_sounds && !room.members.is_empty() {
                            if members.iter().any(|member| {
                                member.id != room.id
                                    && room.members.iter().all(|previous| previous.id != member.id)
                            }) {
                                self.cues.play(Cue::RoomJoined);
                            }
                            if room.members.iter().any(|member| {
                                member.id != room.id
                                    && members.iter().all(|next| next.id != member.id)
                            }) {
                                self.cues.play(Cue::RoomLeft);
                            }
                        }
                        room.members = members;
                    }
                    self.reconcile(ctx, status, watch);
                }
                RoomEvent::Peer { from, message } => {
                    self.peer_message(ctx, from, message, watch, nick, status)
                }
                _ => {}
            }
        }
        if self.room.as_ref().is_some_and(Room::disconnected) {
            self.close_room(ctx, watch);
            self.error = Some("A conexão com a sala foi encerrada.".into());
            return;
        }
        self.viewer_cues(status, room_sounds);
        for event in watch.take_events() {
            self.watch_event(ctx, watch, event);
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
                    if let Err(error) = self.watch_stream(watch, live.key, ViewQuality::Original) {
                        self.error = Some(error.to_string());
                        break;
                    }
                }
            }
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
                let revision = live[&key];
                (revision != reception.revision).then_some((key, reception.quality, revision))
            })
            .collect();
        for (key, quality, revision) in changed {
            self.reconnect(ctx, watch, key, quality, revision);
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

    fn reconnect(
        &mut self,
        ctx: &egui::Context,
        watch: &mut WatchGrid,
        key: StreamKey,
        quality: ViewQuality,
        revision: u64,
    ) {
        let Some(reception) = self.receptions.get(&key) else {
            return;
        };
        let old = reception.request;
        let request = Uuid::new_v4();
        self.unwatch(key, old);
        if let Err(error) = self.relay(
            key.owner,
            PeerMessage::Watch {
                stream: key.stream,
                request,
                quality,
            },
        ) {
            self.fail_watch(ctx, watch, key, error.to_string());
            return;
        }
        self.receptions.insert(
            key,
            Reception {
                request,
                since: Instant::now(),
                phase: WatchPhase::Waiting,
                quality,
                revision,
            },
        );
        watch.reconnect_remote(old, request, quality);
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
                    name: format!("{} · {}", member.nick, stream.title),
                    video: stream.video,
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

    fn watch_stream(
        &mut self,
        watch: &mut WatchGrid,
        key: StreamKey,
        quality: ViewQuality,
    ) -> Result<()> {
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
                quality,
            },
        )?;
        self.dismissed.remove(&key);
        self.receptions.insert(
            key,
            Reception {
                request,
                since: Instant::now(),
                phase: WatchPhase::Waiting,
                quality,
                revision: live.revision,
            },
        );
        watch.start_remote(key, request, quality);
        Ok(())
    }

    fn watch_event(&mut self, ctx: &egui::Context, watch: &mut WatchGrid, event: WatchEvent) {
        let tile = match &event {
            WatchEvent::Join { key, quality } => {
                self.error = self
                    .watch_stream(watch, *key, *quality)
                    .err()
                    .map(|error| error.to_string());
                return;
            }
            WatchEvent::Answer { tile, .. }
            | WatchEvent::Left { tile, .. }
            | WatchEvent::Failed(tile)
            | WatchEvent::Quality { tile, .. } => *tile,
        };
        let Some((&key, reception)) = self
            .receptions
            .iter()
            .find(|(_, reception)| reception.request == tile)
        else {
            return;
        };
        match event {
            WatchEvent::Answer { code, .. } if reception.phase == WatchPhase::Negotiating => {
                match self.relay(
                    key.owner,
                    PeerMessage::Answer {
                        stream: key.stream,
                        request: tile,
                        code,
                    },
                ) {
                    Ok(()) => self.receptions.get_mut(&key).unwrap().phase = WatchPhase::Watching,
                    Err(error) => self.fail_watch(ctx, watch, key, error.to_string()),
                }
            }
            WatchEvent::Answer { .. } => {}
            WatchEvent::Left { retry, .. } => {
                let quality = reception.quality;
                self.receptions.remove(&key);
                self.unwatch(key, tile);
                self.dismissed.insert(key);
                if retry {
                    if let Err(error) = self.watch_stream(watch, key, quality) {
                        self.error = Some(error.to_string());
                    }
                }
            }
            WatchEvent::Quality { quality, .. } => {
                let revision = reception.revision;
                self.reconnect(ctx, watch, key, quality, revision);
            }
            WatchEvent::Failed(_) => {
                self.receptions.get_mut(&key).unwrap().phase = WatchPhase::Failed;
                self.unwatch(key, tile);
            }
            WatchEvent::Join { .. } => unreachable!(),
        }
    }

    fn unwatch(&self, key: StreamKey, request: Uuid) {
        let _ = self.relay(
            key.owner,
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
        if let Some(reception) = self.receptions.get_mut(&key) {
            reception.phase = WatchPhase::Failed;
            let request = reception.request;
            self.host
                .log
                .for_stream(key.stream)
                .warn("recepção", &message);
            watch.fail_remote(ctx, request, message);
            self.unwatch(key, request);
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
            PeerMessage::Watch {
                stream,
                request,
                quality,
            } => {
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
                        result: invite_stream(host, Some(stream), quality)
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
                let key = StreamKey {
                    owner: from,
                    stream,
                };
                let Some(reception) = self.receptions.get_mut(&key) else {
                    return;
                };
                if reception.request != request || reception.phase != WatchPhase::Waiting {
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
            PeerMessage::Unwatch { stream, request } => {
                if self
                    .transmissions
                    .get(&(from, request))
                    .is_some_and(|item| item.stream == stream)
                {
                    let transmission = self.transmissions.remove(&(from, request)).unwrap();
                    self.remove_peer(transmission);
                }
            }
            PeerMessage::Failed {
                stream,
                request,
                message,
            } => {
                let key = StreamKey {
                    owner: from,
                    stream,
                };
                if self
                    .receptions
                    .get(&key)
                    .is_some_and(|item| item.request == request && item.phase != WatchPhase::Failed)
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
            Task::Opened(result) if current => {
                self.busy = false;
                self.opening = None;
                match result {
                    Ok(room) => {
                        let bookmark = room.bookmark();
                        let mut recent = self.recent.clone();
                        recent.retain(|item| !item.same_room(&bookmark));
                        recent.insert(0, bookmark);
                        recent.truncate(RECENT_LIMIT);
                        self.save_recent(recent);
                        self.room = Some(room);
                        self.open = false;
                        self.link.clear();
                    }
                    Err(error) => {
                        self.host.log.warn("sala", format_args!("{error:#}"));
                        self.error = Some(error.to_string());
                    }
                }
                ctx.request_repaint();
            }
            Task::Closed if current => self.busy = false,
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
                            self.transmissions.get_mut(&(to, request)).unwrap().peer =
                                Some(invitation.id);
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
                    self.transmissions.remove(&(to, request));
                    self.remove_peer(Transmission {
                        stream,
                        revision: 0,
                        peer: Some(peer),
                    });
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

    pub fn header(&mut self, ui: &mut egui::Ui) {
        let Some(room) = &self.room else {
            return;
        };
        let participants = room.members.len();
        ui.allocate_ui_with_layout(
            Vec2::new(ui.available_width(), 28.0),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                let id = ui.id().with(("participants", room.id));
                let button = ui
                    .push_id(id, |ui| {
                        icon(ui, Icon::Room, "Participantes da sala", false)
                    })
                    .inner;
                popup(ui, &button, false, |ui| {
                    ui.set_min_width(200.0);
                    ui.label(RichText::new(format!("Participantes ({participants})")).strong());
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .show(ui, |ui| {
                            let mut members: Vec<_> = room.members.iter().collect();
                            members.sort_by_cached_key(|member| {
                                (member.id != room.id, member.nick.to_lowercase())
                            });
                            for member in members {
                                ui.horizontal(|ui| {
                                    ui.label(&member.nick);
                                    if member.id == room.id {
                                        ui.weak("Você");
                                    }
                                });
                            }
                        });
                });
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(&room.title)
                                .strong()
                                .color(palette(ui.ctx()).accent),
                        )
                        .truncate(),
                    );
                });
            },
        );
        if let Some(error) = self.error.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.colored_label(ui.visuals().error_fg_color, error);
                if ui.small_button("Fechar").clicked() {
                    self.error = None;
                }
            });
        }
    }

    pub fn copy_invite(&mut self, ctx: &egui::Context) -> bool {
        let Some(room) = &self.room else {
            return false;
        };
        match room.invite_link() {
            Ok(link) => {
                ctx.copy_text(link);
                true
            }
            Err(error) => {
                self.error = Some(error.to_string());
                false
            }
        }
    }

    pub fn dialog(&mut self, ctx: &egui::Context, nick: &str, watch: &mut WatchGrid) {
        let mut open = self.open;
        if !open {
            return;
        }
        let mut action = None;
        egui::Window::new("Sala")
            .id(egui::Id::new("room-window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(450.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(460.0_f32.min(ctx.screen_rect().width() - 42.0));
                if let Some(room) = &self.room {
                    ui.label(
                        RichText::new(&room.title)
                            .strong()
                            .color(palette(ui.ctx()).accent),
                    );
                    ui.add_space(8.0);
                    if ui
                        .button(if room.creator {
                            "Encerrar sala"
                        } else {
                            "Sair da sala"
                        })
                        .clicked()
                    {
                        action = Some(RoomAction::Leave);
                    }
                } else if self.busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if self.opening.is_some() {
                            "Conectando à sala…"
                        } else {
                            "Encerrando conexão…"
                        });
                        if self.opening.is_some() && ui.small_button("Cancelar").clicked() {
                            action = Some(RoomAction::Cancel);
                        }
                    });
                } else {
                    ui.label("Crie uma sala para reunir seus amigos.");
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.title)
                                .desired_width(265.0)
                                .char_limit(48)
                                .hint_text("Nome da sala (opcional)"),
                        );
                        if ui.add(primary_button(ui, "Criar sala")).clicked() {
                            action = Some(RoomAction::Open(RoomTarget::Create(self.title.clone())));
                        }
                    });
                    ui.add_space(7.0);
                    ui.separator();
                    ui.label("Entrar em uma sala");
                    code_edit(ui, "room-invite", &mut self.link, "Cole o link de convite");
                    if ui
                        .add_enabled(
                            !self.link.trim().is_empty(),
                            primary_button(ui, "Entrar na sala"),
                        )
                        .clicked()
                    {
                        action = Some(RoomAction::Open(RoomTarget::Invite(self.link.clone())));
                    }
                }
                if !self.busy && !self.recent.is_empty() {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Salas recentes").strong());
                        if ui.small_button("Limpar histórico").clicked() {
                            self.confirm_clear = !self.confirm_clear;
                        }
                    });
                    if self.confirm_clear {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Excluir todas as salas salvas?");
                            if ui.small_button("Excluir todas").clicked() {
                                action = Some(RoomAction::Clear);
                            }
                            if ui.small_button("Cancelar").clicked() {
                                self.confirm_clear = false;
                            }
                        });
                    }
                    egui::ScrollArea::vertical()
                        .max_height(152.0)
                        .show(ui, |ui| {
                            for (index, recent) in self.recent.iter().enumerate() {
                                ui.push_id(index, |ui| {
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(ui.available_width(), 28.0),
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if icon(ui, Icon::Close, "Excluir do histórico", false)
                                                .clicked()
                                            {
                                                action = Some(RoomAction::Forget(index));
                                            }
                                            ui.with_layout(
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    if self.room.is_none() {
                                                        let label = if recent.owned() {
                                                            "Reabrir"
                                                        } else {
                                                            "Entrar"
                                                        };
                                                        if ui.small_button(label).clicked() {
                                                            action = Some(RoomAction::Open(
                                                                RoomTarget::Recent(recent.clone()),
                                                            ));
                                                        }
                                                    }
                                                    ui.add(
                                                        egui::Label::new(&recent.title).truncate(),
                                                    )
                                                    .on_hover_text(&recent.title);
                                                },
                                            );
                                        },
                                    );
                                });
                            }
                        });
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        self.open = open;
        if !open {
            self.cancel_open();
            self.confirm_clear = false;
        }
        match action {
            Some(RoomAction::Open(target)) => self.open_room(ctx, nick, target),
            Some(RoomAction::Leave) => self.close_room(ctx, watch),
            Some(RoomAction::Cancel) => self.cancel_open(),
            Some(RoomAction::Forget(index)) => {
                let mut recent = self.recent.clone();
                recent.remove(index);
                self.save_recent(recent);
                self.confirm_clear = false;
            }
            Some(RoomAction::Clear) => {
                self.save_recent(Vec::new());
                self.confirm_clear = false;
            }
            None => {}
        }
    }
}
