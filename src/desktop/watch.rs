use std::sync::mpsc;

use anyhow::{Context, Result, ensure};
use eframe::egui::{self, Color32, Key, Layout, RichText, Vec2};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    diagnostics::Diagnostics,
    media::BroadcastStatus,
    quality::ViewQuality,
    signal::{Kind, Signal},
    viewer::Viewer,
};

use super::{
    broadcast_stats, card,
    style::{Icon, bandwidth, icon, palette, popup, stats_header},
};

const MAX_STREAMS: usize = 8;

struct Connection {
    tile: Uuid,
    result: Result<(Viewer, String)>,
}

pub enum WatchEvent {
    Answer { tile: Uuid, code: String },
    Left { tile: Uuid, retry: bool },
    Failed(Uuid),
    Quality { tile: Uuid, quality: ViewQuality },
}

pub struct WatchGrid {
    streams: Vec<Stream>,
    runtime: Handle,
    log: Diagnostics,
    tx: mpsc::Sender<Connection>,
    rx: mpsc::Receiver<Connection>,
    focused: Option<Uuid>,
    fullscreen: bool,
    pip: Option<Uuid>,
    events: Vec<WatchEvent>,
    mute_all: bool,
}

struct Stream {
    id: Uuid,
    peer: Option<Uuid>,
    name: String,
    connection: State,
    texture: Option<egui::TextureHandle>,
    volume: u32,
    muted: bool,
    mute_all: bool,
    quality: ViewQuality,
}

enum State {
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
    Maximize(Uuid),
    Grid,
    Fullscreen(bool),
    Pip(Uuid),
    Reorder { from: Uuid, to: Uuid },
    Leave(Uuid),
    Retry(Uuid),
    Quality(Uuid, ViewQuality),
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
            pip: None,
            events: Vec::new(),
            mute_all: false,
        }
    }

    pub fn sync_local(&mut self, ctx: &egui::Context, broadcasts: &[BroadcastStatus]) {
        self.streams.retain_mut(|stream| {
            let State::Local(status) = &mut stream.connection else {
                return true;
            };
            if let Some(current) = broadcasts
                .iter()
                .find(|item| item.id == stream.id && item.preview.enabled())
            {
                **status = current.clone();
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
                    peer: None,
                    name: format!("{} · {}", item.nick, item.title),
                    connection: State::Local(Box::new(item.clone())),
                    texture: None,
                    volume: 0,
                    muted: true,
                    mute_all: self.mute_all,
                    quality: ViewQuality::Original,
                });
            }
        }
        if self
            .focused
            .is_some_and(|id| self.streams.iter().all(|stream| stream.id != id))
        {
            self.focused = None;
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            }
        }
        if self
            .pip
            .is_some_and(|id| self.streams.iter().all(|stream| stream.id != id))
        {
            self.pip = None;
        }
    }

    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }

    pub fn update(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message.result {
                Ok((viewer, answer)) => {
                    if let Some(stream) = self.streams.iter_mut().find(|stream| {
                        stream.id == message.tile && matches!(stream.connection, State::Negotiating)
                    }) {
                        viewer.set_volume(stream.volume, stream.muted || stream.mute_all);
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
                        stream.id == message.tile && matches!(stream.connection, State::Negotiating)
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
            let visible = in_pip || self.focused.is_none_or(|id| id == stream.id);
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
                    self.events.push(WatchEvent::Failed(stream.id));
                    if self.pip == Some(stream.id) {
                        self.pip = None;
                    }
                    if self.focused == Some(stream.id) && self.fullscreen {
                        self.fullscreen = false;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
                    }
                }
            }
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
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
                let height = (ui.available_height() - 42.0 - stream.extra_height()).max(90.0);
                if stream
                    .video(ui, Vec2::new(ui.available_width(), height), floating)
                    .double_clicked()
                    || ui.input(|input| input.key_pressed(Key::F11))
                {
                    action = Some(Action::Fullscreen(!self.fullscreen));
                }
                if let Some(control) = stream.controls(ui, mode, floating) {
                    action = Some(control);
                }
            }
        } else if self.streams.is_empty() {
            ui.with_layout(
                Layout::centered_and_justified(egui::Direction::TopDown),
                |ui| {
                    ui.label(
                        RichText::new("Selecione uma transmissão ao vivo ou comece a transmitir.")
                            .color(palette(ui.ctx()).subtext),
                    );
                },
            );
        } else {
            let height = ui.available_height();
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| action = self.grid(ui, height));
        }
        if let Some(action) = action {
            self.apply(ui.ctx(), action);
        }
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
                let height = (ui.available_height() - 39.0).max(40.0);
                stream.video(ui, Vec2::new(ui.available_width(), height), false);
                stream.toolbar(ui, LayoutMode::Pip, true)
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

    fn grid(&mut self, ui: &mut egui::Ui, height: f32) -> Option<Action> {
        let total = self.streams.len();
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
        for (row_index, row) in self.streams.chunks_mut(columns).enumerate() {
            if row_index > 0 {
                ui.add_space(gap);
            }
            ui.columns(columns, |cells| {
                for (stream, cell) in row.iter_mut().zip(cells) {
                    let id = stream.id;
                    let floating = self.pip == Some(id);
                    cell.push_id(id, |cell| {
                        let (inner, dropped) = cell.dnd_drop_zone::<Uuid, _>(card(cell), |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.horizontal(|ui| {
                                ui.dnd_drag_source(ui.id().with("drag"), id, |ui| {
                                    let (grip, _) = ui.allocate_exact_size(
                                        Vec2::splat(16.0),
                                        egui::Sense::hover(),
                                    );
                                    for offset in [-4.0, 0.0, 4.0] {
                                        let center = grip.center() + Vec2::new(0.0, offset);
                                        ui.painter().line_segment(
                                            [
                                                center - Vec2::new(5.0, 0.0),
                                                center + Vec2::new(5.0, 0.0),
                                            ],
                                            egui::Stroke::new(1.5_f32, palette(ui.ctx()).accent),
                                        );
                                    }
                                })
                                .response
                                .on_hover_text("Arraste para reorganizar a grade");
                                stream.heading(ui);
                            });
                            let width = ui.available_width();
                            let video = stream.video(
                                ui,
                                Vec2::new(
                                    width,
                                    (row_height - 88.0 - stream.extra_height()).max(85.0),
                                ),
                                floating,
                            );
                            if video.double_clicked() {
                                return Some(Action::Maximize(id));
                            }
                            stream.controls(ui, LayoutMode::Grid, floating)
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
            Action::Maximize(id) => {
                self.focused = Some(id);
                if self.pip == Some(id) {
                    self.pip = None;
                }
            }
            Action::Grid => {
                self.focused = None;
                if self.fullscreen {
                    self.set_fullscreen(ctx, false);
                }
            }
            Action::Fullscreen(active) => self.set_fullscreen(ctx, active),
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
            Action::Quality(tile, quality) => {
                self.events.push(WatchEvent::Quality { tile, quality });
            }
            Action::Leave(id) | Action::Retry(id) => {
                let retry = matches!(action, Action::Retry(_));
                if self.remove_tile(ctx, id) {
                    self.events.push(WatchEvent::Left { tile: id, retry });
                }
            }
        }
    }

    fn remove_tile(&mut self, ctx: &egui::Context, id: Uuid) -> bool {
        let Some(index) = self.streams.iter().position(|stream| stream.id == id) else {
            return false;
        };
        if self.pip == Some(id) {
            self.pip = None;
        }
        if self.focused == Some(id) {
            self.focused = None;
            if self.fullscreen {
                self.set_fullscreen(ctx, false);
            }
        }
        let stream = self.streams.remove(index);
        match stream.connection {
            State::Local(status) => status.preview.set_enabled(false),
            connection => close(&self.runtime, connection),
        }
        stream.peer.is_some()
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, active: bool) {
        self.fullscreen = active;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(active));
    }

    pub fn take_events(&mut self) -> Vec<WatchEvent> {
        std::mem::take(&mut self.events)
    }

    pub fn can_join(&self) -> bool {
        self.streams
            .iter()
            .filter(|stream| {
                stream.peer.is_some() && !matches!(stream.connection, State::Failed(_))
            })
            .count()
            < MAX_STREAMS
    }

    pub fn add_remote(
        &mut self,
        tile: Uuid,
        peer: Uuid,
        name: String,
        volume: u32,
        quality: ViewQuality,
    ) {
        self.streams.push(Stream {
            id: tile,
            peer: Some(peer),
            name,
            connection: State::Joining,
            texture: None,
            volume,
            muted: false,
            mute_all: self.mute_all,
            quality,
        });
    }

    pub fn muted_all(&self) -> bool {
        self.mute_all
    }

    pub fn toggle_mute_all(&mut self) {
        self.mute_all = !self.mute_all;
        for stream in &mut self.streams {
            stream.mute_all = self.mute_all;
            stream.apply_volume();
        }
    }

    pub fn reconnect_remote(&mut self, current: Uuid, next: Uuid, quality: ViewQuality) {
        let Some(stream) = self
            .streams
            .iter_mut()
            .find(|item| item.id == current && item.peer.is_some())
        else {
            return;
        };
        close(
            &self.runtime,
            std::mem::replace(&mut stream.connection, State::Joining),
        );
        stream.id = next;
        stream.quality = quality;
        stream.texture = None;
        if self.focused == Some(current) {
            self.focused = Some(next);
        }
        if self.pip == Some(current) {
            self.pip = Some(next);
        }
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
            .find(|stream| stream.id == tile)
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

    pub fn fail_remote(&mut self, ctx: &egui::Context, tile: Uuid, message: String) {
        if let Some(stream) = self
            .streams
            .iter_mut()
            .find(|item| item.id == tile && item.peer.is_some())
        {
            let state = std::mem::replace(&mut stream.connection, State::Failed(message));
            close(&self.runtime, state);
            stream.texture = None;
            if self.pip == Some(tile) {
                self.pip = None;
            }
            if self.focused == Some(tile) && self.fullscreen {
                self.set_fullscreen(ctx, false);
            }
        }
    }

    pub fn remove_remote(&mut self, ctx: &egui::Context, tile: Uuid) {
        if self
            .streams
            .iter()
            .any(|stream| stream.id == tile && stream.peer.is_some())
        {
            self.remove_tile(ctx, tile);
        }
    }
}

impl Stream {
    fn viewer(&self) -> Option<&Viewer> {
        match &self.connection {
            State::Watching { viewer, .. } => Some(viewer),
            _ => None,
        }
    }

    fn status(&self) -> &str {
        match &self.connection {
            State::Local(_) => "Prévia local",
            State::Joining => "Aguardando a transmissão…",
            State::Negotiating => "Conectando…",
            State::Watching { viewer, .. } => viewer.state(),
            State::Failed(_) => "Encerrada",
        }
    }

    fn heading(&self, ui: &mut egui::Ui) {
        if matches!(self.connection, State::Local(_)) {
            ui.colored_label(palette(ui.ctx()).accent, "Prévia");
        }
        ui.add(egui::Label::new(RichText::new(&self.name).strong()).truncate())
            .on_hover_text(&self.name);
    }

    fn extra_height(&self) -> f32 {
        match &self.connection {
            State::Failed(_) => 26.0,
            _ => 0.0,
        }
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
        ui.painter().rect_filled(rect, 7.0, palette(ui.ctx()).crust);
        if let Some(texture) = self.texture.as_ref().filter(|_| !floating) {
            let size = texture.size_vec2();
            let scale = (rect.width() / size.x).min(rect.height() / size.y);
            ui.painter().image(
                texture.id(),
                egui::Rect::from_center_size(rect.center(), size * scale),
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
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

    fn controls(&mut self, ui: &mut egui::Ui, mode: LayoutMode, floating: bool) -> Option<Action> {
        if let State::Failed(error) = &self.connection {
            let retry = ui
                .horizontal(|ui| {
                    let retry = ui.button("Tentar novamente").clicked();
                    ui.add(
                        egui::Label::new(RichText::new(error).color(ui.visuals().error_fg_color))
                            .truncate(),
                    )
                    .on_hover_text(error);
                    retry
                })
                .inner;
            if retry {
                return Some(Action::Retry(self.id));
            }
        }
        self.toolbar(ui, mode, floating)
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, mode: LayoutMode, floating: bool) -> Option<Action> {
        let mut action = None;
        egui::Frame::new()
            .fill(palette(ui.ctx()).crust)
            .corner_radius(16.0)
            .inner_margin(2)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    if icon(
                        ui,
                        Icon::Pip,
                        if floating { "Fechar PiP" } else { "Abrir PiP" },
                        floating,
                    )
                    .clicked()
                    {
                        action = Some(Action::Pip(self.id));
                    }
                    match mode {
                        LayoutMode::Grid => {
                            if icon(ui, Icon::Focus, "Maximizar na janela", false).clicked() {
                                action = Some(Action::Maximize(self.id));
                            }
                        }
                        LayoutMode::Focus | LayoutMode::Fullscreen => {
                            if icon(ui, Icon::Grid, "Voltar à grade", false).clicked() {
                                action = Some(Action::Grid);
                            }
                            if icon(
                                ui,
                                Icon::Fullscreen,
                                if mode == LayoutMode::Fullscreen {
                                    "Sair da tela cheia"
                                } else {
                                    "Tela cheia"
                                },
                                mode == LayoutMode::Fullscreen,
                            )
                            .clicked()
                            {
                                action = Some(Action::Fullscreen(mode != LayoutMode::Fullscreen));
                            }
                        }
                        _ => {}
                    }
                    if self.peer.is_some() {
                        if icon(
                            ui,
                            if self.muted { Icon::Muted } else { Icon::Audio },
                            if self.muted { "Ativar som" } else { "Mutar" },
                            self.muted,
                        )
                        .clicked()
                        {
                            self.muted = !self.muted;
                            self.apply_volume();
                        }
                        let volume = icon(ui, Icon::Volume, "Ajustar volume", false);
                        popup(ui, &volume, true, |ui| {
                            ui.set_min_width(205.0);
                            ui.label("Volume da transmissão");
                            if ui
                                .add(egui::Slider::new(&mut self.volume, 0..=150).suffix("%"))
                                .changed()
                            {
                                self.apply_volume();
                            }
                        });
                    }
                    if self.peer.is_some() {
                        let quality = icon(
                            ui,
                            Icon::Quality,
                            "Qualidade da transmissão",
                            self.quality == ViewQuality::Economy,
                        );
                        popup(ui, &quality, true, |ui| {
                            ui.set_min_width(130.0);
                            for option in [ViewQuality::Original, ViewQuality::Economy] {
                                if ui
                                    .selectable_label(self.quality == option, option.label())
                                    .clicked()
                                    && self.quality != option
                                {
                                    action = Some(Action::Quality(self.id, option));
                                }
                            }
                        });
                    }
                    let stats = icon(ui, Icon::Stats, "Estatísticas da transmissão", false);
                    popup(ui, &stats, true, |ui| self.stats(ui));
                    if icon(
                        ui,
                        Icon::Leave,
                        if self.peer.is_some() {
                            "Sair da transmissão"
                        } else {
                            "Ocultar minha prévia"
                        },
                        false,
                    )
                    .clicked()
                    {
                        action = Some(Action::Leave(self.id));
                    }
                });
            });
        action
    }

    fn apply_volume(&self) {
        if let Some(viewer) = self.viewer() {
            viewer.set_volume(self.volume, self.muted || self.mute_all);
        }
    }

    fn stats(&self, ui: &mut egui::Ui) {
        if let State::Local(status) = &self.connection {
            return broadcast_stats(ui, status);
        }
        ui.set_min_width(297.0);
        let mut items = vec![self.status().to_owned()];
        if let Some(viewer) = self.viewer() {
            let (width, height) = viewer.video_size();
            if width > 0 {
                items.push(format!("Recebendo {width} × {height} · {} fps", viewer.fps));
            }
            let network = *viewer.network.lock().unwrap();
            items.push(format!("Taxa recebida · {}", bandwidth(network.kbps)));
            let jitter = network
                .video
                .jitter_ms
                .or(network.audio.jitter_ms)
                .map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms"));
            let loss = network
                .video
                .lost_packets
                .or(network.audio.lost_packets)
                .map_or_else(|| "—".into(), |lost| lost.to_string());
            items.push(format!("Jitter {jitter} · Pacotes perdidos {loss}"));
            let peak = viewer
                .audio_dbfs
                .map_or_else(|| "Silêncio".into(), |db| format!("{db:.1} dBFS"));
            items.push(format!("Pico de áudio · {peak}"));
        }
        let report = format!("{}\n{}", self.name, items.join("\n"));
        stats_header(ui, &self.name, &report);
        for item in items {
            ui.label(item);
        }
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
