use std::{
    collections::BTreeMap,
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Align, Color32, Key, Layout, Rect, RichText, Vec2};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    diagnostics::Diagnostics,
    display::Kind as CaptureKind,
    media::BroadcastStatus,
    preferences::{read_config, write_config},
    profile::Profile,
    quality::{Resolution, VideoProfile},
    room::StreamKey,
    signal::{Kind, Signal},
    viewer::Viewer,
};

use super::{
    broadcast_stats, card, primary_button, profile_ui,
    rooms::Live,
    style::{Icon, bandwidth, control_icon, icon, palette, stats_header},
};

const MAX_STREAMS: usize = 8;
const VOLUMES_FILE: &str = "volumes.json";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct StreamAudio {
    volume: u32,
    muted: bool,
}

fn audio_key(nick: &str) -> String {
    nick.trim().to_lowercase()
}

struct Connection {
    tile: Uuid,
    result: Result<(Viewer, String)>,
}

pub enum WatchEvent {
    Join { key: StreamKey },
    Answer { tile: Uuid, code: String },
    Left { tile: Uuid, retry: bool },
    Failed(Uuid),
}

pub(super) enum LocalAction {
    Audio(Uuid),
    Quality(Uuid, Option<VideoProfile>),
    Video(Uuid, CaptureKind),
    Stop(Uuid),
    RemoveViewer(Uuid, Uuid),
}

pub struct WatchGrid {
    streams: Vec<Stream>,
    runtime: Handle,
    log: Diagnostics,
    tx: mpsc::Sender<Connection>,
    rx: mpsc::Receiver<Connection>,
    focused: Option<Uuid>,
    fullscreen: bool,
    focus_before_fullscreen: Option<Uuid>,
    pip: Option<Uuid>,
    events: Vec<WatchEvent>,
    local_actions: Vec<LocalAction>,
    camera_available: bool,
    saved_audio: BTreeMap<String, StreamAudio>,
    saved_audio_dirty: Option<Instant>,
}

struct Stream {
    id: Uuid,
    remote: Option<Remote>,
    name: String,
    nick_len: usize,
    profile: Profile,
    connection: State,
    texture: Option<egui::TextureHandle>,
    volume: u32,
    muted: bool,
    volume_dirty: bool,
    collapsed: bool,
    volume_open: bool,
}

struct Remote {
    key: StreamKey,
    request: Option<Uuid>,
}

enum State {
    Idle,
    Local(Box<BroadcastStatus>),
    Joining,
    Negotiating,
    Watching { viewer: Box<Viewer> },
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LayoutMode {
    Grid,
    Focus,
    Fullscreen,
    Pip,
}

enum Action {
    Join(StreamKey),
    Collapse(Uuid, bool),
    Maximize(Uuid),
    Grid,
    Fullscreen(Uuid),
    Pip(Uuid),
    Reorder { from: Uuid, to: Uuid },
    Leave(Uuid),
    Retry(Uuid),
    Local(LocalAction),
}

impl WatchGrid {
    pub fn new(runtime: Handle, log: Diagnostics) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            streams: Vec::new(),
            runtime,
            log,
            tx,
            rx,
            focused: None,
            fullscreen: false,
            focus_before_fullscreen: None,
            pip: None,
            events: Vec::new(),
            local_actions: Vec::new(),
            camera_available: false,
            saved_audio: read_config(VOLUMES_FILE),
            saved_audio_dirty: None,
        }
    }

    pub fn sync_local(
        &mut self,
        ctx: &egui::Context,
        broadcasts: &[BroadcastStatus],
        nick: &str,
        profile: &Profile,
    ) {
        self.streams.retain_mut(|stream| {
            let State::Local(status) = &mut stream.connection else {
                return true;
            };
            if let Some(current) = broadcasts
                .iter()
                .find(|item| item.id == stream.id && item.preview.enabled())
            {
                **status = current.clone();
                stream.name = format!("{nick} · {}", current.title);
                stream.nick_len = nick.len();
                stream.profile.clone_from(profile);
                true
            } else {
                status.preview.set_target(None);
                false
            }
        });
        for item in broadcasts.iter().filter(|item| item.preview.enabled()) {
            if self.streams.iter().all(|stream| stream.id != item.id) {
                self.streams.push(Stream {
                    id: item.id,
                    remote: None,
                    name: format!("{nick} · {}", item.title),
                    nick_len: nick.len(),
                    profile: profile.clone(),
                    connection: State::Local(Box::new(item.clone())),
                    texture: None,
                    volume: 0,
                    muted: true,
                    volume_dirty: false,
                    collapsed: false,
                    volume_open: false,
                });
            }
        }
        self.check_layout(ctx);
    }

    pub fn sync_catalogue(&mut self, ctx: &egui::Context, catalogue: &[Live]) {
        self.streams.retain_mut(|stream| {
            let Some(remote) = &mut stream.remote else {
                return true;
            };
            if let Some(live) = catalogue.iter().find(|live| live.key == remote.key) {
                stream.name = format!("{} · {}", live.nick, live.title);
                stream.nick_len = live.nick.len();
                stream.profile.clone_from(&live.profile);
                true
            } else {
                close(
                    &self.runtime,
                    std::mem::replace(&mut stream.connection, State::Idle),
                );
                false
            }
        });
        for live in catalogue {
            if self.streams.iter().any(|stream| {
                stream
                    .remote
                    .as_ref()
                    .is_some_and(|remote| remote.key == live.key)
            }) {
                continue;
            }
            let audio = self
                .saved_audio
                .get(&audio_key(&live.nick))
                .copied()
                .map(|saved| StreamAudio {
                    volume: saved.volume.min(150),
                    muted: saved.muted,
                })
                .unwrap_or(StreamAudio {
                    volume: 100,
                    muted: false,
                });
            self.streams.push(Stream {
                id: Uuid::new_v4(),
                remote: Some(Remote {
                    key: live.key,
                    request: None,
                }),
                name: format!("{} · {}", live.nick, live.title),
                nick_len: live.nick.len(),
                profile: live.profile.clone(),
                connection: State::Idle,
                texture: None,
                volume: audio.volume,
                muted: audio.muted,
                volume_dirty: false,
                collapsed: false,
                volume_open: false,
            });
        }
        self.check_layout(ctx);
    }

    fn check_layout(&mut self, ctx: &egui::Context) {
        for id in [self.focused, self.pip].into_iter().flatten() {
            if self.streams.iter().all(|stream| stream.id != id) {
                self.clear_tile_layout(ctx, id);
            }
        }
    }

    fn clear_tile_layout(&mut self, ctx: &egui::Context, id: Uuid) {
        if self.pip == Some(id) {
            self.pip = None;
        }
        if self.focused == Some(id) {
            self.focused = None;
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            }
        }
    }

    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        self.sync_saved_audio(false);
        while let Ok(message) = self.rx.try_recv() {
            match message.result {
                Ok((viewer, answer)) => {
                    if let Some(stream) = self.streams.iter_mut().find(|stream| {
                        stream.request() == Some(message.tile)
                            && matches!(stream.connection, State::Negotiating)
                    }) {
                        viewer.set_volume(stream.volume, stream.muted);
                        stream.connection = State::Watching {
                            viewer: Box::new(viewer),
                        };
                        self.events.push(WatchEvent::Answer {
                            tile: message.tile,
                            code: answer,
                        });
                    } else {
                        self.runtime.spawn_blocking(move || drop(viewer));
                    }
                }
                Err(error) => {
                    self.log
                        .warn("recepção", format_args!("Falha ao entrar · {error:#}"));
                    if let Some(stream) = self.streams.iter_mut().find(|stream| {
                        stream.request() == Some(message.tile)
                            && matches!(stream.connection, State::Negotiating)
                    }) {
                        stream.connection = State::Failed(format!("{error:#}"));
                        self.events.push(WatchEvent::Failed(message.tile));
                    }
                }
            }
        }
        if self.fullscreen && ctx.input(|input| input.key_pressed(Key::Escape)) {
            self.set_fullscreen(ctx, false);
        }
        for stream in &mut self.streams {
            let in_pip = self.pip == Some(stream.id);
            let visible =
                !stream.is_collapsed() && (in_pip || self.focused.is_none_or(|id| id == stream.id));
            let viewport = if in_pip {
                pip_viewport()
            } else {
                egui::ViewportId::ROOT
            };
            match &stream.connection {
                State::Watching { viewer, .. } => {
                    viewer.set_viewport(viewport);
                    viewer.set_visible(visible);
                }
                State::Local(status) => status
                    .preview
                    .set_target(visible.then(|| (ctx.clone(), viewport))),
                _ => {}
            }
            if !visible {
                stream.texture = None;
            }
        }
    }

    pub fn poll(&mut self, ctx: &egui::Context) {
        let mut exit_fullscreen = false;
        for stream in &mut self.streams {
            if let State::Watching { viewer, .. } = &mut stream.connection {
                if let Err(error) = viewer.poll() {
                    self.log.warn("recepção", format_args!("{error:#}"));
                    let state = std::mem::replace(
                        &mut stream.connection,
                        State::Failed(format!("{error:#}")),
                    );
                    close(&self.runtime, state);
                    stream.texture = None;
                    if let Some(request) = stream.request() {
                        self.events.push(WatchEvent::Failed(request));
                    }
                    if self.pip == Some(stream.id) {
                        self.pip = None;
                    }
                    if self.focused == Some(stream.id) && self.fullscreen {
                        exit_fullscreen = true;
                    }
                }
            }
        }
        if exit_fullscreen {
            self.set_fullscreen(ctx, false);
        }
    }

    pub(super) fn set_camera_available(&mut self, available: bool) {
        self.camera_available = available;
    }

    pub fn receiving_count(&self) -> usize {
        self.streams
            .iter()
            .filter(|stream| match &stream.connection {
                State::Watching { viewer } => viewer.receiving_video(),
                _ => false,
            })
            .count()
    }

    pub fn show(&mut self, ui: &mut egui::Ui) -> Option<egui::Response> {
        let mut action = None;
        if let Some(id) = self.focused {
            if let Some(stream) = self.streams.iter_mut().find(|stream| stream.id == id) {
                let floating = self.pip == Some(id);
                if !self.fullscreen {
                    ui.horizontal(|ui| stream.heading(ui));
                }
                let mode = if self.fullscreen {
                    LayoutMode::Fullscreen
                } else {
                    LayoutMode::Focus
                };
                let size = Vec2::new(ui.available_width(), ui.available_height().max(90.0));
                action = stream.tile(ui, size, mode, floating, self.camera_available);
                if ui.input(|input| input.key_pressed(Key::F11)) {
                    action = Some(Action::Fullscreen(id));
                }
            }
        } else if self.streams.is_empty() {
            return Some(
                ui.vertical_centered(|ui| {
                    ui.add_space(((ui.available_height() - 105.0) * 0.5).max(0.0));
                    ui.add(
                        egui::Label::new(
                            RichText::new("Nenhuma transmissão ao vivo.")
                                .color(palette(ui.ctx()).subtext),
                        )
                        .selectable(false),
                    );
                    ui.add(
                        egui::Label::new(RichText::new("Seja o primeiro").weak()).selectable(false),
                    );
                    ui.add_space(8.0);
                    ui.add_sized([162.0, 30.0], primary_button(ui, "Iniciar transmissão"))
                })
                .inner,
            );
        } else {
            action = self.collapsed_cards(ui);
            if self.streams.iter().any(|stream| !stream.is_collapsed()) {
                let height = ui.available_height();
                let grid_action = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.grid(ui, height))
                    .inner;
                action = action.or(grid_action);
            }
        }
        if let Some(action) = action {
            self.apply(ui.ctx(), action);
        }
        None
    }

    pub fn show_pip(&mut self, ctx: &egui::Context) {
        let Some(id) = self.pip else {
            return;
        };
        let Some(stream) = self.streams.iter_mut().find(|stream| stream.id == id) else {
            self.pip = None;
            return;
        };
        let title = format!("Janjinha PiP · {}", stream.name);
        let builder = egui::ViewportBuilder::default()
            .with_app_id("io.github.SmileZ115.Janjinha.PiP")
            .with_title(&title)
            .with_inner_size([370.0, 245.0])
            .with_min_inner_size([245.0, 150.0])
            .with_always_on_top()
            .with_taskbar(false);
        let action = ctx.show_viewport_immediate(pip_viewport(), builder, |ctx, class| {
            let content = |ui: &mut egui::Ui| {
                let size = ui.available_size();
                stream.tile(ui, size, LayoutMode::Pip, false, self.camera_available)
            };
            if class == egui::ViewportClass::Embedded {
                let mut visible = true;
                let action = egui::Window::new(&title)
                    .default_size([370.0, 240.0])
                    .open(&mut visible)
                    .show(ctx, content)
                    .and_then(|window| window.inner.flatten());
                return action.or_else(|| (!visible).then_some(Action::Pip(id)));
            }
            if ctx.input(|input| input.viewport().close_requested()) {
                return Some(Action::Pip(id));
            }
            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(palette(ctx).crust).inner_margin(5))
                .show(ctx, content)
                .inner
        });
        if let Some(action) = action {
            self.apply(ctx, action);
        }
    }

    fn collapsed_cards(&self, ui: &mut egui::Ui) -> Option<Action> {
        if !self.streams.iter().any(Stream::is_collapsed) {
            return None;
        }
        let mut action = None;
        let colors = palette(ui.ctx());
        egui::ScrollArea::horizontal()
            .id_salt("streams-recolhidas")
            .max_height(44.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for stream in self.streams.iter().filter(|stream| stream.is_collapsed()) {
                        ui.push_id(stream.id, |ui| {
                            egui::Frame::new()
                                .fill(colors.mantle)
                                .stroke(egui::Stroke::new(1.0_f32, colors.border))
                                .corner_radius(8)
                                .inner_margin(egui::Margin::symmetric(6, 2))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.allocate_ui(Vec2::new(162.0, 26.0), |ui| {
                                            stream.name_label(ui)
                                        })
                                        .inner
                                        .on_hover_text(&stream.name);
                                        if stream.remote.is_some()
                                            && icon(ui, Icon::Play, "Assistir à transmissão", false)
                                                .clicked()
                                        {
                                            action = stream.watch_action();
                                        }
                                        if icon(ui, Icon::Restore, "Expandir cartão", false)
                                            .clicked()
                                        {
                                            action = Some(Action::Collapse(stream.id, false));
                                        }
                                    });
                                });
                        });
                    }
                });
            });
        ui.add_space(5.0);
        action
    }

    fn grid(&mut self, ui: &mut egui::Ui, height: f32) -> Option<Action> {
        let mut streams: Vec<_> = self
            .streams
            .iter_mut()
            .filter(|stream| !stream.is_collapsed())
            .collect();
        let total = streams.len();
        let fitted = ((ui.available_width() / 276.0) as usize).clamp(1, 4);
        let balanced = match total {
            1 => 1,
            2..=4 => 2,
            5..=9 => 3,
            _ => 4,
        };
        let columns = fitted.min(balanced);
        let rows = total.div_ceil(columns);
        let gap = 9.0;
        let row_height = ((height - gap * (rows - 1) as f32) / rows as f32).max(190.0);
        let mut action = None;
        for (row_index, row) in streams.chunks_mut(columns).enumerate() {
            if row_index > 0 {
                ui.add_space(gap);
            }
            ui.columns(columns, |cells| {
                for (stream, cell) in row.iter_mut().zip(cells) {
                    let id = stream.id;
                    let floating = self.pip == Some(id);
                    cell.push_id(id, |cell| {
                        let frame = card(cell);
                        let padding = frame.total_margin().sum().y;
                        let (inner, dropped) = cell.dnd_drop_zone::<Uuid, _>(frame, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            let top = ui.cursor().top();
                            let minimized = ui
                                .horizontal(|ui| {
                                    let title = |ui: &mut egui::Ui| {
                                        ui.dnd_drag_source(ui.id().with("drag"), id, |ui| {
                                            stream.heading(ui)
                                        })
                                        .response
                                        .on_hover_text("Arraste o título para reorganizar a grade");
                                    };
                                    if matches!(stream.connection, State::Idle) {
                                        let width = (ui.available_width()
                                            - 28.0
                                            - ui.spacing().item_spacing.x)
                                            .max(0.0);
                                        ui.allocate_ui_with_layout(
                                            Vec2::new(width, 28.0),
                                            Layout::left_to_right(Align::Center),
                                            title,
                                        );
                                        icon(ui, Icon::Minimize, "Minimizar cartão", false)
                                            .clicked()
                                    } else {
                                        title(ui);
                                        false
                                    }
                                })
                                .inner;
                            let heading = ui.cursor().top() - top;
                            let size = Vec2::new(
                                ui.available_width(),
                                (row_height - padding - heading).max(110.0),
                            );
                            let tile_action = stream.tile(
                                ui,
                                size,
                                LayoutMode::Grid,
                                floating,
                                self.camera_available,
                            );
                            if minimized {
                                Some(Action::Collapse(id, true))
                            } else {
                                tile_action
                            }
                        });
                        if let Some(from) = dropped.filter(|from| **from != id) {
                            action = Some(Action::Reorder {
                                from: *from,
                                to: id,
                            });
                        } else if inner.inner.is_some() {
                            action = inner.inner;
                        }
                    });
                }
            });
        }
        action
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Local(action) => self.queue_local_action(action),
            Action::Join(key) => self.events.push(WatchEvent::Join { key }),
            Action::Collapse(id, collapsed) => {
                if let Some(stream) = self.streams.iter_mut().find(|stream| stream.id == id) {
                    stream.collapsed = collapsed;
                }
                if collapsed {
                    self.clear_tile_layout(ctx, id);
                }
            }
            Action::Maximize(id) => {
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }
                self.focused = Some(id);
                if self.pip == Some(id) {
                    self.pip = None;
                }
            }
            Action::Grid => {
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }
                self.focused = None;
            }
            Action::Fullscreen(id) => {
                let active = !self.fullscreen || self.focused != Some(id);
                if active {
                    if !self.fullscreen {
                        self.focus_before_fullscreen = self.focused;
                    }
                    self.focused = Some(id);
                }
                if self.pip == Some(id) {
                    self.pip = None;
                }
                self.set_fullscreen(ctx, active);
            }
            Action::Pip(id) => {
                self.pip = (self.pip != Some(id)).then_some(id);
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }
                if self.pip.is_some() && self.focused == Some(id) {
                    self.focused = None;
                }
            }
            Action::Reorder { from, to } => {
                let start = self.streams.iter().position(|stream| stream.id == from);
                let end = self.streams.iter().position(|stream| stream.id == to);
                if let (Some(start), Some(end)) = (start, end) {
                    let stream = self.streams.remove(start);
                    self.streams.insert(end, stream);
                }
            }
            Action::Leave(id) | Action::Retry(id) => {
                let retry = matches!(action, Action::Retry(_));
                self.leave_tile(ctx, id, retry);
            }
        }
    }

    fn leave_tile(&mut self, ctx: &egui::Context, id: Uuid, retry: bool) {
        let Some(index) = self.streams.iter().position(|stream| stream.id == id) else {
            return;
        };
        self.clear_tile_layout(ctx, id);
        let stream = &mut self.streams[index];
        if let Some(remote) = &mut stream.remote {
            if let Some(request) = remote.request.take() {
                self.events.push(WatchEvent::Left {
                    tile: request,
                    retry,
                });
            }
            close(
                &self.runtime,
                std::mem::replace(&mut stream.connection, State::Idle),
            );
            stream.texture = None;
            stream.volume_open = false;
        } else {
            if let State::Local(status) = &stream.connection {
                status.preview.set_enabled(false);
            }
            self.streams.remove(index);
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, active: bool) {
        if self.fullscreen && !active {
            self.focused = self.focus_before_fullscreen.take().filter(|id| {
                self.streams
                    .iter()
                    .any(|stream| stream.id == *id && !stream.is_collapsed())
            });
        }
        self.fullscreen = active;
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::Fullscreen(active),
        );
        #[cfg(windows)]
        ctx.send_viewport_cmd_to(
            egui::ViewportId::ROOT,
            egui::ViewportCommand::WindowLevel(if active {
                egui::WindowLevel::AlwaysOnTop
            } else {
                egui::WindowLevel::Normal
            }),
        );
    }

    pub(super) fn queue_local_action(&mut self, action: LocalAction) {
        self.local_actions.push(action);
    }

    pub(super) fn take_local_actions(&mut self) -> Vec<LocalAction> {
        std::mem::take(&mut self.local_actions)
    }

    pub fn take_events(&mut self) -> Vec<WatchEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn can_join(&self) -> bool {
        self.streams
            .iter()
            .filter(|stream| {
                stream.remote.is_some()
                    && !matches!(stream.connection, State::Failed(_) | State::Idle)
            })
            .count()
            < MAX_STREAMS
    }

    pub fn start_remote(&mut self, key: StreamKey, request: Uuid) {
        if let Some(stream) = self.streams.iter_mut().find(|stream| {
            stream
                .remote
                .as_ref()
                .is_some_and(|remote| remote.key == key)
        }) {
            if let Some(remote) = &mut stream.remote {
                remote.request = Some(request);
            }
            stream.connection = State::Joining;
        }
    }

    pub fn reconnect_remote(&mut self, current: Uuid, next: Uuid) {
        let Some(stream) = self
            .streams
            .iter_mut()
            .find(|item| item.request() == Some(current))
        else {
            return;
        };
        close(
            &self.runtime,
            std::mem::replace(&mut stream.connection, State::Joining),
        );
        if let Some(remote) = &mut stream.remote {
            remote.request = Some(next);
        }
        stream.texture = None;
    }

    pub fn accept_offer(
        &mut self,
        ctx: &egui::Context,
        tile: Uuid,
        code: &str,
        nick: &str,
    ) -> Result<()> {
        let stream = self
            .streams
            .iter_mut()
            .find(|stream| stream.request() == Some(tile))
            .context("A transmissão foi fechada.")?;
        ensure!(
            matches!(stream.connection, State::Joining),
            "Esta transmissão já está sendo conectada."
        );
        let signal = Signal::decode(code, Kind::Offer)?;
        stream.connection = State::Negotiating;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let log = self.log.clone();
        let nick = nick.to_owned();
        self.runtime.spawn_blocking(move || {
            let result = Viewer::connect(signal, nick, ctx.clone(), log);
            let _ = tx.send(Connection { tile, result });
            ctx.request_repaint();
        });
        Ok(())
    }

    fn sync_saved_audio(&mut self, force: bool) {
        let mut changed = false;
        for stream in &mut self.streams {
            if stream.volume_dirty {
                stream.volume_dirty = false;
                if stream.remote.is_some() {
                    let key = audio_key(&stream.name[..stream.nick_len]);
                    if !key.is_empty() {
                        self.saved_audio.insert(
                            key,
                            StreamAudio {
                                volume: stream.volume.min(150),
                                muted: stream.muted,
                            },
                        );
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.saved_audio_dirty = Some(Instant::now());
        }
        let should_flush = self
            .saved_audio_dirty
            .is_some_and(|since| force || since.elapsed() >= Duration::from_millis(400));
        if should_flush {
            self.saved_audio_dirty = None;
            let _ = write_config(VOLUMES_FILE, &self.saved_audio);
        }
    }

    pub fn fail_remote(&mut self, ctx: &egui::Context, tile: Uuid, message: String) {
        if let Some(stream) = self
            .streams
            .iter_mut()
            .find(|item| item.request() == Some(tile))
        {
            let state = std::mem::replace(&mut stream.connection, State::Failed(message));
            close(&self.runtime, state);
            stream.texture = None;
            let id = stream.id;
            if self.pip == Some(id) {
                self.pip = None;
            }
            if self.focused == Some(id) && self.fullscreen {
                self.set_fullscreen(ctx, false);
            }
        }
    }
}

impl Stream {
    fn is_collapsed(&self) -> bool {
        self.collapsed && matches!(self.connection, State::Idle | State::Local(_))
    }

    fn watch_action(&self) -> Option<Action> {
        self.remote.as_ref().map(|remote| Action::Join(remote.key))
    }

    fn request(&self) -> Option<Uuid> {
        self.remote.as_ref().and_then(|remote| remote.request)
    }

    fn viewer(&self) -> Option<&Viewer> {
        match &self.connection {
            State::Watching { viewer, .. } => Some(viewer),
            _ => None,
        }
    }

    fn status(&self) -> &str {
        match &self.connection {
            State::Idle => "Ao vivo",
            State::Local(_) => "Prévia local",
            State::Joining => "Aguardando a transmissão…",
            State::Negotiating => "Conectando…",
            State::Watching { viewer, .. } => viewer.state(),
            State::Failed(_) => "Encerrada",
        }
    }

    fn name_label(&self, ui: &mut egui::Ui) -> egui::Response {
        let (nick, title) = self.name.split_at(self.nick_len);
        profile_ui::nick(ui, &self.profile, nick, title, 14.0, egui::Sense::hover())
    }

    fn heading(&self, ui: &mut egui::Ui) {
        if matches!(self.connection, State::Local(_)) {
            ui.colored_label(palette(ui.ctx()).accent, "Prévia");
        }
        self.name_label(ui).on_hover_text(&self.name);
    }

    fn video(&mut self, ui: &mut egui::Ui, size: Vec2, floating: bool) -> egui::Response {
        if !floating {
            let frame = match &self.connection {
                State::Local(status) => status.preview.frame(),
                State::Watching { viewer, .. } => {
                    viewer.set_render_width(size.x * ui.ctx().pixels_per_point());
                    viewer.frame()
                }
                _ => Ok(None),
            };
            match frame {
                Ok(Some(image)) => {
                    if let Some(texture) = &mut self.texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    } else {
                        self.texture = Some(ui.ctx().load_texture(
                            self.id.to_string(),
                            image,
                            egui::TextureOptions::LINEAR,
                        ));
                    }
                }
                Ok(None) => {}
                Err(_) => self.texture = None,
            }
        }
        let (rect, response) =
            ui.allocate_exact_size(size.max(Vec2::splat(1.0)), egui::Sense::click());
        ui.painter().rect_filled(rect, 7.0, Color32::BLACK);
        if let Some(texture) = self.texture.as_ref().filter(|_| !floating) {
            let size = texture.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            ui.painter().image(
                texture.id(),
                egui::Rect::from_center_size(rect.center(), size * scale),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else if !matches!(self.connection, State::Idle | State::Failed(_)) {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                if floating {
                    "Em modo PiP"
                } else {
                    self.status()
                },
                egui::TextStyle::Body.resolve(ui.style()),
                palette(ui.ctx()).subtext,
            );
        }
        response
    }

    fn tile(
        &mut self,
        ui: &mut egui::Ui,
        size: Vec2,
        mode: LayoutMode,
        floating: bool,
        camera_available: bool,
    ) -> Option<Action> {
        let video = self.video(ui, size, floating);
        if let State::Idle = self.connection {
            let button = Rect::from_center_size(video.rect.center(), Vec2::new(170.0, 34.0));
            return if ui
                .put(button, primary_button(ui, "Assistir à transmissão"))
                .clicked()
            {
                self.watch_action()
            } else {
                None
            };
        }
        if let State::Failed(error) = &self.connection {
            let button = Rect::from_center_size(
                video.rect.center() - Vec2::new(0.0, 12.0),
                Vec2::new(148.0, 32.0),
            );
            if ui
                .put(button, primary_button(ui, "Tentar novamente"))
                .on_hover_text(error)
                .clicked()
            {
                return Some(Action::Retry(self.id));
            }
        }
        if video.double_clicked() && !matches!(self.connection, State::Failed(_)) {
            return Some(if mode == LayoutMode::Grid {
                Action::Maximize(self.id)
            } else {
                Action::Fullscreen(self.id)
            });
        }

        let mut action = None;
        video.context_menu(|ui| {
            ui.set_min_width(160.0);
            if let State::Local(status) = &self.connection {
                action = self
                    .local_menu(ui, status, camera_available)
                    .map(Action::Local);
            } else {
                ui.menu_button("Estatísticas", |ui| self.stats(ui));
            }
        });
        let hover_id = video.id.with("toolbar-activity");
        let pointer = ui
            .input(|input| input.pointer.hover_pos())
            .filter(|pos| video.rect.contains(*pos) || self.volume_open);
        let now = Instant::now();
        let tools_visible = ui.data_mut(|data| {
            let Some(pos) = pointer else {
                data.remove::<(egui::Pos2, Instant)>(hover_id);
                return false;
            };
            let (last, activity) = data.get_temp_mut_or_insert_with(hover_id, || (pos, now));
            if *last != pos {
                *last = pos;
                *activity = now;
            }
            now.duration_since(*activity) < Duration::from_secs(3)
        });
        if action.is_none() && !video.context_menu_opened() && tools_visible {
            return self.toolbar(ui, video.rect, mode, floating);
        }
        self.volume_open = false;
        action
    }

    fn local_menu(
        &self,
        ui: &mut egui::Ui,
        status: &BroadcastStatus,
        camera_available: bool,
    ) -> Option<LocalAction> {
        let id = self.id;
        let mut action = None;
        ui.menu_button("Trocar vídeo", |ui| {
            for &kind in CaptureKind::available(camera_available) {
                if ui.button(kind.title()).clicked() {
                    action = Some(LocalAction::Video(id, kind));
                    ui.close_menu();
                }
            }
        });
        if ui.button("Trocar áudio").clicked() {
            action = Some(LocalAction::Audio(id));
            ui.close_menu();
        }
        ui.menu_button("Qualidade da transmissão", |ui| {
            let mut profile = ui
                .data(|data| data.get_temp::<VideoProfile>(ui.id()))
                .unwrap_or(VideoProfile {
                    resolution: Resolution::ALL
                        .into_iter()
                        .rfind(|r| r.dimensions().1 <= status.preset.height)
                        .unwrap_or(Resolution::P360),
                    fps: status.preset.fps,
                    kbps: status.target_kbps,
                });
            egui::ComboBox::from_id_salt("resolução")
                .selected_text(profile.resolution.label())
                .show_ui(ui, |ui| {
                    for resolution in Resolution::ALL {
                        ui.selectable_value(
                            &mut profile.resolution,
                            resolution,
                            resolution.label(),
                        );
                    }
                });
            ui.add(egui::Slider::new(&mut profile.fps, 30..=60).text("FPS alvo"));
            ui.add(
                egui::Slider::new(&mut profile.kbps, 420..=30_000)
                    .step_by(100.0)
                    .suffix(" kb/s"),
            );
            let profile_id = ui.id();
            ui.data_mut(|data| data.insert_temp(profile_id, profile));
            ui.horizontal(|ui| {
                if ui.button("Aplicar").clicked() {
                    action = Some(LocalAction::Quality(id, Some(profile)));
                }
                if ui.button("Automática").clicked() {
                    action = Some(LocalAction::Quality(id, None));
                }
            });
            if matches!(action, Some(LocalAction::Quality(..))) {
                ui.data_mut(|data| data.remove::<VideoProfile>(profile_id));
                ui.close_menu();
            }
        });
        ui.menu_button("Estatísticas", |ui| broadcast_stats(ui, status));
        if !status.peers.is_empty() {
            ui.menu_button("Espectadores", |ui| {
                for peer in &status.peers {
                    let short = peer.id.simple().to_string();
                    let nick = peer.nick.as_deref().unwrap_or(&short[..8]);
                    if ui.button(format!("Remover {nick}")).clicked() {
                        action = Some(LocalAction::RemoveViewer(id, peer.id));
                        ui.close_menu();
                    }
                }
            });
        }
        action
    }

    fn toolbar(
        &mut self,
        ui: &mut egui::Ui,
        video: Rect,
        mode: LayoutMode,
        floating: bool,
    ) -> Option<Action> {
        let own = matches!(self.connection, State::Local(_));
        let audio = !own && self.viewer().is_none_or(|viewer| viewer.has_audio);
        let count = if own {
            6.0
        } else if audio {
            5.0
        } else {
            4.0
        };
        let width = count * 28.0 + (count - 1.0) * 2.0 + 6.0;
        let rect = Rect::from_center_size(
            egui::pos2(video.center().x, video.bottom() - 23.0),
            Vec2::new(width, 34.0),
        );
        let mut tools = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("stream-tools")
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        let mut action = None;
        let p = palette(ui.ctx());
        egui::Frame::new()
            .fill(p.crust)
            .stroke(egui::Stroke::new(1.0_f32, p.border))
            .corner_radius(17.0)
            .inner_margin(2)
            .show(&mut tools, |ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                let pip = floating || mode == LayoutMode::Pip;
                if control_icon(ui, Icon::Pip, "Picture-in-Picture", pip)
                    .on_hover_text(if pip { "Fechar PiP" } else { "Abrir PiP" })
                    .clicked()
                {
                    action = Some(Action::Pip(self.id));
                }
                let focused = mode == LayoutMode::Focus;
                let focus_label = if focused {
                    "Voltar à grade"
                } else {
                    "Maximizar na grade"
                };
                if control_icon(
                    ui,
                    if focused { Icon::Grid } else { Icon::Focus },
                    focus_label,
                    focused,
                )
                .on_hover_text(focus_label)
                .clicked()
                {
                    action = Some(if focused {
                        Action::Grid
                    } else {
                        Action::Maximize(self.id)
                    });
                }
                let fullscreen = mode == LayoutMode::Fullscreen;
                let fullscreen_label = if fullscreen {
                    "Sair da tela cheia"
                } else {
                    "Tela cheia"
                };
                if control_icon(
                    ui,
                    if fullscreen {
                        Icon::ExitFullscreen
                    } else {
                        Icon::Fullscreen
                    },
                    fullscreen_label,
                    fullscreen,
                )
                .on_hover_text(fullscreen_label)
                .clicked()
                {
                    action = Some(Action::Fullscreen(self.id));
                }
                if audio {
                    self.volume_control(ui, video);
                }
                if own && icon(ui, Icon::Minimize, "Minimizar prévia", false).clicked() {
                    action = Some(Action::Collapse(self.id, true));
                }
                let leave = if own {
                    "Sair da prévia"
                } else {
                    "Sair da transmissão"
                };
                if icon(ui, Icon::Leave, leave, false).clicked() {
                    action = Some(Action::Leave(self.id));
                }
                if own && icon(ui, Icon::StopBroadcast, "Encerrar transmissão", false).clicked() {
                    action = Some(Action::Local(LocalAction::Stop(self.id)));
                }
            });
        action
    }

    fn volume_control(&mut self, ui: &mut egui::Ui, video: Rect) {
        let button = control_icon(
            ui,
            if self.muted { Icon::Muted } else { Icon::Audio },
            if self.muted { "Ativar som" } else { "Mutar" },
            self.muted,
        );
        if button.clicked() {
            self.muted = !self.muted;
            self.volume_dirty = true;
            self.apply_volume();
        }

        let width = 166.0;
        let left = (button.rect.center().x - width / 2.0)
            .max(video.left() + 5.0)
            .min(video.right() - width - 5.0);
        let rect = Rect::from_min_size(
            egui::pos2(left, button.rect.top() - 41.0),
            Vec2::new(width, 37.0),
        );
        let over_panel = ui.rect_contains_pointer(rect.union(button.rect));
        self.volume_open = button.hovered() || (self.volume_open && over_panel);
        if !self.volume_open {
            return;
        }
        let p = palette(ui.ctx());
        let mut panel = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("volume")
                .max_rect(rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        egui::Frame::new()
            .fill(p.crust)
            .stroke(egui::Stroke::new(1.0_f32, p.border))
            .corner_radius(10.0)
            .inner_margin(7)
            .show(&mut panel, |ui| {
                ui.spacing_mut().slider_width = 104.0;
                if ui
                    .add(egui::Slider::new(&mut self.volume, 0..=150).suffix("%"))
                    .on_hover_text("Volume da transmissão")
                    .changed()
                {
                    self.volume_dirty = true;
                    self.apply_volume();
                }
            });
    }

    fn apply_volume(&self) {
        if let Some(viewer) = self.viewer() {
            viewer.set_volume(self.volume, self.muted);
        }
    }

    fn stats(&self, ui: &mut egui::Ui) {
        ui.set_min_width(297.0);
        let mut items = vec![self.status().to_owned()];
        if let Some(viewer) = self.viewer() {
            let (width, height) = viewer.video_size();
            if width > 0 {
                items.push(format!("Recebendo {width} × {height} · {} fps", viewer.fps));
                items.push(format!("Na interface · {} fps", viewer.render_fps));
            }
            append_network_stats(&mut items, viewer);
            items.push(format!("Buffer de reprodução · {} ms", viewer.buffer_ms()));
            if viewer.has_audio {
                let peak = viewer
                    .audio_dbfs
                    .map_or_else(|| "Silêncio".into(), |db| format!("{db:.1} dBFS"));
                items.push(format!("Pico de áudio · {peak}"));
            } else {
                items.push("Sem faixa de áudio".into());
            }
        }
        let report = format!("{}\n{}", self.name, items.join("\n"));
        stats_header(ui, &self.name, &report);
        for item in items {
            ui.label(item);
        }
    }
}

fn append_network_stats(items: &mut Vec<String>, viewer: &Viewer) {
    if let Ok(network) = viewer.network.try_lock() {
        items.push(format!("Taxa recebida · {}", bandwidth(network.kbps)));
        for (media, link) in [("Vídeo", network.video), ("Áudio", network.audio)] {
            let jitter = link
                .jitter_ms
                .map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms"));
            let loss = link
                .fraction_lost
                .map_or_else(|| "—".into(), |part| format!("{:.1}%", part * 100.0));
            items.push(format!("{media} · jitter {jitter} · perda {loss}"));
        }
    }
}

impl Drop for WatchGrid {
    fn drop(&mut self) {
        self.sync_saved_audio(true);
    }
}

fn close(runtime: &Handle, connection: State) {
    if let State::Watching { viewer, .. } = connection {
        viewer.set_volume(0, true);
        viewer.set_visible(false);
        runtime.spawn_blocking(move || drop(viewer));
    }
}

fn pip_viewport() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("janjinha-pip")
}
