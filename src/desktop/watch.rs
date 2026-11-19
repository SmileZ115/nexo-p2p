use std::sync::mpsc;

use anyhow::{Result, anyhow};
use eframe::egui::{self, Color32, Key, Layout, RichText, Vec2};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    diagnostics::Diagnostics,
    media::BroadcastStatus,
    signal::{Kind, Signal},
    viewer::Viewer,
};

use super::{
    ACCENT, broadcast_stats, card, code_edit, primary_button,
    style::{CRUST, Icon, SUBTEXT, bandwidth, icon, popup, stats_header},
};

const MAX_STREAMS: usize = 8;

struct Connection {
    tile: Uuid,
    result: Result<(Viewer, String)>,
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
    dialog: bool,
    label: String,
    offer: String,
    form_error: Option<String>,
}

struct Stream {
    id: Uuid,
    peer: Option<Uuid>,
    name: String,
    connection: State,
    texture: Option<egui::TextureHandle>,
    volume: u32,
    muted: bool,
}

enum State {
    Local(Box<BroadcastStatus>),
    Joining,
    Watching { viewer: Box<Viewer>, answer: String },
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
            dialog: false,
            label: String::new(),
            offer: String::new(),
            form_error: None,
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
                    if let Some(stream) = self
                        .streams
                        .iter_mut()
                        .find(|stream| stream.id == message.tile)
                    {
                        viewer.set_volume(stream.volume, stream.muted);
                        stream.connection = State::Watching {
                            viewer: Box::new(viewer),
                            answer,
                        };
                    } else {
                        self.runtime.spawn_blocking(move || drop(viewer));
                    }
                }
                Err(error) => {
                    self.log
                        .warn("recepção", format_args!("Falha ao entrar · {error:#}"));
                    if let Some(stream) = self
                        .streams
                        .iter_mut()
                        .find(|stream| stream.id == message.tile)
                    {
                        stream.connection = State::Failed(format!("{error:#}"));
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
                        RichText::new("Inicie uma captura ou abra um convite pela barra inferior.")
                            .color(SUBTEXT),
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
                .frame(egui::Frame::new().fill(CRUST).inner_margin(5))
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
                        let (inner, dropped) = cell.dnd_drop_zone::<Uuid, _>(card(), |ui| {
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
                                            egui::Stroke::new(1.5_f32, ACCENT),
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
            Action::Leave(id) | Action::Retry(id) => {
                if self.pip == Some(id) {
                    self.pip = None;
                }
                if let Some(index) = self.streams.iter().position(|stream| stream.id == id) {
                    let stream = self.streams.remove(index);
                    if let Some(peer) = stream.peer {
                        self.log.info(
                            "recepção",
                            format_args!("amigo={} saída solicitada", short_id(peer)),
                        );
                    }
                    match stream.connection {
                        State::Local(status) => status.preview.set_enabled(false),
                        connection => close(&self.runtime, connection),
                    }
                    if matches!(action, Action::Retry(_)) {
                        self.open_join(stream.name);
                    }
                }
                if self.focused == Some(id) {
                    self.focused = None;
                    if self.fullscreen {
                        self.set_fullscreen(ctx, false);
                    }
                }
            }
        }
    }

    fn set_fullscreen(&mut self, ctx: &egui::Context, active: bool) {
        self.fullscreen = active;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(active));
    }

    pub fn join_open(&self) -> bool {
        self.dialog
    }

    pub fn close_join(&mut self) {
        self.dialog = false;
    }

    pub fn toggle_join(&mut self) {
        if self.dialog {
            self.close_join();
        } else {
            self.open_join(String::new());
        }
    }

    fn open_join(&mut self, name: String) {
        self.label = name;
        self.offer.clear();
        self.form_error = None;
        self.dialog = true;
    }

    pub fn join_dialog(&mut self, ctx: &egui::Context, nick: &str, volume: u32) {
        if !self.dialog {
            return;
        }
        let mut open = self.dialog;
        let mut join = false;
        egui::Window::new("Entrar em transmissão")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(470.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(470.0_f32.min((ctx.screen_rect().width() - 56.0).max(230.0)));
                ui.label("Convite");
                code_edit(
                    ui,
                    "offer",
                    &mut self.offer,
                    "Cole o convite de quem está transmitindo",
                );
                ui.label("Nome da transmissão (opcional)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.label)
                        .desired_width(f32::INFINITY)
                        .char_limit(45),
                );
                if let Some(error) = &self.form_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.add_space(8.0);
                join = ui
                    .add_enabled(
                        !self.offer.trim().is_empty(),
                        primary_button("Gerar resposta e entrar"),
                    )
                    .clicked();
            });
        self.dialog = open;
        if join {
            if let Err(error) = self.join(ctx, nick, volume) {
                self.form_error = Some(format!("{error:#}"));
            }
        }
    }

    fn join(&mut self, ctx: &egui::Context, nick: &str, volume: u32) -> Result<()> {
        anyhow::ensure!(
            self.streams
                .iter()
                .filter(|stream| stream.peer.is_some())
                .count()
                < MAX_STREAMS,
            "Feche uma transmissão para abrir outra."
        );
        let signal = Signal::decode(&self.offer, Kind::Offer)?;
        if self
            .streams
            .iter()
            .any(|stream| stream.peer == Some(signal.id))
        {
            return Err(anyhow!("Esse convite já está aberto na grade."));
        }
        let alias = self.label.trim();
        let title = if alias.is_empty() {
            signal.title.as_deref()
        } else {
            Some(alias)
        };
        let name = match (signal.nick.as_deref(), title) {
            (Some(nick), Some(title)) if nick != title => format!("{nick} · {title}"),
            (Some(name), _) | (None, Some(name)) => name.to_owned(),
            (None, None) => format!("Transmissão {}", short_id(signal.id)),
        };
        let tile = Uuid::new_v4();
        self.streams.push(Stream {
            id: tile,
            peer: Some(signal.id),
            name,
            connection: State::Joining,
            texture: None,
            volume,
            muted: false,
        });
        self.dialog = false;
        self.offer.clear();
        self.label.clear();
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
            State::Joining => "Preparando resposta…",
            State::Watching { viewer, .. } => viewer.state(),
            State::Failed(_) => "Encerrada",
        }
    }

    fn heading(&self, ui: &mut egui::Ui) {
        if matches!(self.connection, State::Local(_)) {
            ui.colored_label(ACCENT, "Prévia");
        }
        ui.add(egui::Label::new(RichText::new(&self.name).strong()).truncate())
            .on_hover_text(&self.name);
    }

    fn extra_height(&self) -> f32 {
        match &self.connection {
            State::Watching { viewer, .. } if !viewer.connected() => 26.0,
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
        ui.painter().rect_filled(rect, 7.0, CRUST);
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
                SUBTEXT,
            );
        }
        response
    }

    fn controls(&mut self, ui: &mut egui::Ui, mode: LayoutMode, floating: bool) -> Option<Action> {
        if let State::Watching { viewer, answer } = &self.connection {
            if !viewer.connected() {
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Copiar resposta").clicked() {
                        ui.ctx().copy_text(answer.clone());
                    }
                });
            }
        }
        if let State::Failed(error) = &self.connection {
            let retry = ui
                .horizontal(|ui| {
                    let retry = ui.button("Usar novo convite").clicked();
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
            .fill(CRUST)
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
            viewer.set_volume(self.volume, self.muted);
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

fn short_id(id: Uuid) -> String {
    id.simple().to_string()[..8].to_owned()
}
