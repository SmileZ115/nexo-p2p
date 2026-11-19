mod diagnostics_panel;
mod style;
mod watch;

use std::{
    future::Future,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use axum::{Json, extract::State};
use eframe::egui::{self, Align, Layout, RichText, Vec2};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    Answer, Host, Remove, Start, Status, answer, audio, display, invite,
    media::{self, PRESETS},
    quality, remove, signal, start_broadcast, stop,
};

use style::{
    ACCENT, BACKGROUND, BORDER, Icon, MANTLE, SURFACE, bandwidth, icon, popup, stats_header,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Broadcast,
    Watch,
    Diagnostics,
}

enum Event {
    Displays(Vec<display::Display>),
    Sources(Result<Vec<audio::App>>),
    Broadcast(Result<Option<Uuid>>),
    Upload(Result<u32>),
}

struct Desktop {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    tab: Tab,
    screens: Vec<display::Display>,
    screen: usize,
    preset: usize,
    automatic: bool,
    upload_mbps: f64,
    measuring: bool,
    upload_error: Option<String>,
    nick: String,
    nick_input: String,
    per_app: bool,
    sources: Vec<audio::App>,
    source: Option<usize>,
    loading_sources: bool,
    source_error: Option<String>,
    status: Status,
    host_busy: bool,
    host_error: Option<String>,
    selected_peer: Option<Uuid>,
    reply: String,
    watch: watch::WatchGrid,
    diagnostics: diagnostics_panel::Panel,
    last_poll: Instant,
}

pub fn run(host: Arc<Host>, runtime: Handle) -> Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id("io.github.SmileZ115.Janjinha")
        .with_inner_size([1190.0, 750.0])
        .with_min_inner_size([620.0, 490.0]);
    if let Ok(icon) =
        eframe::icon_data::from_png_bytes(include_bytes!("../packaging/linux/janjinha.png"))
    {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Janjinha",
        options,
        Box::new(move |cc| {
            style::install(&cc.egui_ctx);
            let (tx, rx) = mpsc::channel();
            let watch = watch::WatchGrid::new(runtime.clone(), host.log.clone());
            let app = Desktop {
                host,
                runtime,
                tx,
                rx,
                tab: Tab::Broadcast,
                screens: Vec::new(),
                screen: 0,
                preset: 1,
                automatic: false,
                upload_mbps: 0.0,
                measuring: false,
                upload_error: None,
                nick: String::new(),
                nick_input: String::new(),
                per_app: false,
                sources: Vec::new(),
                source: None,
                loading_sources: false,
                source_error: None,
                status: Status {
                    broadcast: None,
                    error: None,
                    starting: false,
                },
                host_busy: false,
                host_error: None,
                selected_peer: None,
                reply: String::new(),
                watch,
                diagnostics: Default::default(),
                last_poll: Instant::now(),
            };
            app.refresh_displays(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!("Falha ao abrir a janela da Janjinha: {error}"))
}

impl Desktop {
    fn submit(&self, ctx: &egui::Context, task: impl Future<Output = Event> + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.runtime.spawn(async move {
            let _ = tx.send(task.await);
            ctx.request_repaint();
        });
    }

    fn refresh_displays(&self, ctx: &egui::Context) {
        let test = self.host.options.test_pattern;
        self.submit(ctx, async move {
            Event::Displays(
                tokio::task::spawn_blocking(move || display::list(test))
                    .await
                    .unwrap_or_default(),
            )
        });
    }

    fn refresh_sources(&mut self, ctx: &egui::Context) {
        self.loading_sources = true;
        self.source_error = None;
        self.source = None;
        self.submit(ctx, async {
            Event::Sources(
                tokio::task::spawn_blocking(audio::applications)
                    .await
                    .map_err(Into::into)
                    .and_then(|result| result),
            )
        });
    }

    fn host_action(
        &mut self,
        ctx: &egui::Context,
        task: impl Future<Output = Result<Option<Uuid>>> + Send + 'static,
    ) {
        self.host_busy = true;
        self.host_error = None;
        self.submit(ctx, async move { Event::Broadcast(task.await) });
    }

    fn events(&mut self) {
        for event in self.rx.try_iter() {
            match event {
                Event::Displays(displays) => {
                    self.screens = displays;
                    if !self.screens.iter().any(|display| display.id == self.screen) {
                        self.screen = self.screens.first().map_or(0, |display| display.id);
                    }
                }
                Event::Sources(result) => {
                    self.loading_sources = false;
                    match result {
                        Ok(sources) => self.sources = sources,
                        Err(error) => {
                            self.sources.clear();
                            self.source_error = Some(format!("{error:#}"));
                            self.host.log.warn(
                                "áudio",
                                format_args!("Lista de aplicativos indisponível · {error:#}"),
                            );
                        }
                    }
                }
                Event::Upload(result) => {
                    self.measuring = false;
                    match result {
                        Ok(kbps) => self.upload_mbps = f64::from(kbps) / 1000.0,
                        Err(error) => self.upload_error = Some(format!("{error:#}")),
                    }
                }
                Event::Broadcast(result) => {
                    self.host_busy = false;
                    match result {
                        Ok(Some(id)) => {
                            self.selected_peer = Some(id);
                            self.reply.clear();
                        }
                        Ok(None) => {}
                        Err(error) => self.host_error = Some(format!("{error:#}")),
                    }
                }
            }
        }
    }

    fn broadcast(&mut self, ui: &mut egui::Ui) {
        ui.heading("Transmitir");
        ui.add_space(12.0);
        let host = self.host.clone();
        if self.status.broadcast.is_some() {
            card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                self.active_broadcast(ui);
            });
        } else if self.status.starting || self.host_busy {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Preparando a captura…");
                if self.status.starting && ui.button("Cancelar").clicked() {
                    self.runtime.spawn(stop(State(host)));
                }
            });
        } else {
            card().show(ui, |ui| {
                ui.set_min_width(ui.available_width().min(640.0));
                self.capture_settings(ui);
            });
        }
        if let Some(error) = self.status.error.as_ref().or(self.host_error.as_ref()) {
            ui.add_space(10.0);
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn capture_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.label(RichText::new("Tela").strong());
        ui.horizontal_wrapped(|ui| {
            let label = self
                .screens
                .iter()
                .find(|screen| screen.id == self.screen)
                .map_or_else(|| "Nenhuma tela disponível".to_owned(), display_label);
            egui::ComboBox::from_id_salt("screen")
                .width(290.0)
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for screen in &self.screens {
                        ui.selectable_value(&mut self.screen, screen.id, display_label(screen));
                    }
                });
            if ui.button("Atualizar telas").clicked() {
                self.refresh_displays(&ctx);
            }
        });
        ui.add_space(12.0);
        ui.label(RichText::new("Qualidade").strong());
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(self.automatic, "Automático").clicked() {
                self.automatic = true;
            }
            for (index, preset) in PRESETS.iter().enumerate() {
                if ui
                    .selectable_label(
                        !self.automatic && self.preset == index,
                        format!("{}p / {} fps", preset.height, preset.fps),
                    )
                    .clicked()
                {
                    self.preset = index;
                    self.automatic = false;
                }
            }
        });
        if self.automatic {
            ui.horizontal_wrapped(|ui| {
                ui.label("Upload disponível");
                ui.add(
                    egui::DragValue::new(&mut self.upload_mbps)
                        .range(0.0..=1000.0)
                        .speed(0.1)
                        .fixed_decimals(2)
                        .suffix(" Mb/s"),
                )
                .on_hover_text("Deixe em zero para começar com uma estimativa.");
                if ui
                    .add_enabled(!self.measuring, egui::Button::new("Medir upload"))
                    .on_hover_text(
                        "Usa o teste público da Cloudflare com até 3 MB de dados de teste.",
                    )
                    .clicked()
                {
                    self.measuring = true;
                    self.upload_error = None;
                    self.submit(&ctx, async {
                        Event::Upload(
                            tokio::task::spawn_blocking(quality::measure_upload)
                                .await
                                .map_err(Into::into)
                                .and_then(|result| result),
                        )
                    });
                }
                if self.measuring {
                    ui.spinner();
                }
            });
            if let Some(error) = &self.upload_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        } else {
            let preset = PRESETS[self.preset];
            ui.collapsing("Detalhes do vídeo", |ui| {
                ui.label(format!(
                    "Resolução máxima · {} × {}",
                    preset.width, preset.height
                ));
                ui.label(format!("Taxa de quadros · até {} fps", preset.fps));
                ui.label(format!(
                    "Bitrate alvo · {} kb/s por espectador",
                    preset.kbps
                ));
            });
        }
        ui.add_space(12.0);
        ui.label(RichText::new("Fonte de áudio").strong());
        if self.host.options.test_pattern {
            ui.label("Tom estéreo de teste");
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut self.per_app, false, "Sistema inteiro");
                if ui
                    .radio_value(&mut self.per_app, true, "Um aplicativo")
                    .changed()
                    && !self.loading_sources
                {
                    self.refresh_sources(&ctx);
                }
            });
            if self.per_app {
                ui.horizontal_wrapped(|ui| {
                    let label = self
                        .source
                        .and_then(|index| self.sources.get(index))
                        .map_or("Selecione o aplicativo", |source| &source.label);
                    egui::ComboBox::from_id_salt("audio-source")
                        .width(290.0)
                        .selected_text(label)
                        .show_ui(ui, |ui| {
                            for (index, source) in self.sources.iter().enumerate() {
                                ui.selectable_value(&mut self.source, Some(index), &source.label);
                            }
                        });
                    if ui
                        .add_enabled(
                            !self.loading_sources,
                            egui::Button::new("Atualizar aplicativos"),
                        )
                        .clicked()
                    {
                        self.refresh_sources(&ctx);
                    }
                    if self.loading_sources {
                        ui.spinner();
                    }
                });
                if let Some(error) = &self.source_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else if cfg!(target_os = "linux") {
                    ui.weak("Inicie o som no aplicativo e atualize a lista se ele não aparecer.");
                } else {
                    ui.weak("Abra a janela do aplicativo que você quer compartilhar.");
                }
            }
        }
        let audio = if self.per_app {
            self.source
                .and_then(|index| self.sources.get(index))
                .cloned()
                .map(audio::Source::Application)
        } else {
            Some(audio::Source::System)
        };
        ui.add_space(18.0);
        let can_start = audio.is_some() && !self.screens.is_empty();
        if ui
            .add_enabled(can_start, primary_button("Iniciar transmissão"))
            .clicked()
        {
            if let Some(audio) = audio {
                let start = Start {
                    display: self.screen,
                    preset: if self.automatic {
                        "auto"
                    } else {
                        PRESETS[self.preset].id
                    }
                    .into(),
                    upload_kbps: (self.automatic && self.upload_mbps > 0.0)
                        .then(|| (self.upload_mbps * 1000.0).round() as u32),
                    nick: self.nick.clone(),
                    audio,
                };
                let host = self.host.clone();
                self.host_action(&ctx, async move {
                    start_broadcast(host, start).await.map(|_| None)
                });
            }
        }
    }

    fn active_broadcast(&mut self, ui: &mut egui::Ui) {
        let Some(status) = self.status.broadcast.as_ref() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.colored_label(ACCENT, format!("{} · Transmitindo", status.nick));
            broadcast_stats(ui, status);
        });
        ui.label(format!(
            "{} × {} · {} fps · {} · áudio da fonte {}",
            status.preset.width,
            status.preset.height,
            status.preset.fps,
            status.codec,
            status.audio_source
        ));
        if let Some(sample) = status.metrics {
            let audio = sample
                .audio_dbfs
                .map_or_else(|| "silêncio".into(), |db| format!("{db:.0} dBFS"));
            ui.weak(format!(
                "{} fps codificados · {} kb/s · áudio {audio}",
                sample.encoded_fps, sample.video_kbps
            ));
        }
        ui.add_space(10.0);
        let mut action = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.host_busy, primary_button("Novo convite"))
                .clicked()
            {
                action = Some(HostAction::Invite);
            }
            if ui
                .add_enabled(!self.host_busy, egui::Button::new("Encerrar transmissão"))
                .clicked()
            {
                action = Some(HostAction::Stop);
            }
            if self.host_busy {
                ui.spinner();
            }
        });
        if !status.peers.is_empty() {
            ui.add_space(12.0);
            ui.separator();
            ui.label(RichText::new("Amigos").strong());
        }
        for peer in &status.peers {
            ui.horizontal_wrapped(|ui| {
                let short = peer.id.simple().to_string();
                ui.label(format!(
                    "{} · {}",
                    peer.nick.as_deref().unwrap_or(&short[..8]),
                    peer_state(peer.state)
                ));
                if let Some(code) = &peer.invite {
                    if ui.button("Copiar convite").clicked() {
                        ui.ctx().copy_text(code.clone());
                    }
                    if ui
                        .selectable_label(self.selected_peer == Some(peer.id), "Inserir resposta")
                        .clicked()
                    {
                        self.selected_peer = Some(peer.id);
                        self.reply.clear();
                    }
                }
                if ui
                    .add_enabled(!self.host_busy, egui::Button::new("Remover"))
                    .clicked()
                {
                    action = Some(HostAction::Remove(peer.id));
                }
            });
        }
        if let Some(id) = self.selected_peer.filter(|id| {
            status
                .peers
                .iter()
                .any(|peer| peer.id == *id && peer.invite.is_some())
        }) {
            ui.add_space(8.0);
            code_edit(
                ui,
                "reply",
                &mut self.reply,
                "Cole a resposta do amigo aqui",
            );
            if ui
                .add_enabled(
                    !self.host_busy && !self.reply.trim().is_empty(),
                    primary_button("Conectar amigo"),
                )
                .clicked()
            {
                action = Some(HostAction::Answer(id, std::mem::take(&mut self.reply)));
            }
        }
        if let Some(action) = action {
            let host = self.host.clone();
            self.host_action(ui.ctx(), async move {
                match action {
                    HostAction::Invite => {
                        return invite(State(host))
                            .await
                            .map(|value| Some(value.0.id))
                            .map_err(|error| error.0);
                    }
                    HostAction::Stop => stop(State(host)).await,
                    HostAction::Remove(id) => remove(State(host), Json(Remove { id })).await,
                    HostAction::Answer(id, code) => {
                        answer(State(host), Json(Answer { id, code })).await
                    }
                }
                .map(|_| None)
                .map_err(|error| error.0)
            });
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.last_poll.elapsed() < Duration::from_millis(300) {
            return;
        }
        self.last_poll = Instant::now();
        if let Ok(session) = self.host.session.try_lock() {
            self.status = Status {
                broadcast: session.broadcast.as_ref().map(media::Broadcast::status),
                error: session.error.clone(),
                starting: session.starting.is_some(),
            };
        }
        self.watch.poll(ctx);
    }

    fn identity(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND))
            .show(ctx, |_| {});
        egui::Window::new("Seu nick")
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(330.0)
            .show(ctx, |ui| {
                ui.label("Seus amigos verão este nome na transmissão.");
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.nick_input)
                        .hint_text("Escolha um nick")
                        .char_limit(24)
                        .desired_width(320.0),
                );
                if self.nick_input.is_empty() {
                    input.request_focus();
                }
                let nick = signal::nickname(&self.nick_input);
                let enter =
                    input.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                if ui
                    .add_enabled(nick.is_some(), primary_button("Entrar na Janjinha"))
                    .clicked()
                    || enter
                {
                    if let Some(nick) = nick {
                        self.nick = nick;
                        self.nick_input.clear();
                    }
                }
            });
    }

    fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("navigation")
            .exact_width(168.0)
            .resizable(false)
            .frame(
                egui::Frame::new()
                    .fill(MANTLE)
                    .inner_margin(16)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER)),
            )
            .show(ctx, |ui| {
                ui.label(RichText::new("Janjinha").size(25.0).strong().color(ACCENT));
                ui.add_space(16.0);
                for (tab, label) in [
                    (Tab::Broadcast, "Transmitir"),
                    (Tab::Watch, "Assistir"),
                    (Tab::Diagnostics, "Diagnóstico"),
                ] {
                    let text = if tab == Tab::Watch && !self.watch.streams().is_empty() {
                        format!("{label}   {}", self.watch.streams().len())
                    } else {
                        label.into()
                    };
                    if ui
                        .add_sized(
                            [ui.available_width(), 34.0],
                            egui::Button::new(text).selected(self.tab == tab),
                        )
                        .clicked()
                    {
                        self.tab = tab;
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                    ui.weak(format!("Janjinha {}", env!("CARGO_PKG_VERSION")));
                    ui.label(RichText::new(&self.nick).strong());
                    ui.label(if self.host.options.lan {
                        "Rede local"
                    } else {
                        "Conexão P2P"
                    });
                });
            });
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.events();
        if self.nick.is_empty() {
            self.identity(ctx);
            return;
        }
        self.poll(ctx);
        if !self.watch.fullscreen() {
            self.sidebar(ctx);
        }
        self.watch.update(ctx, self.tab == Tab::Watch);
        let margin = if self.watch.fullscreen() { 0 } else { 22 };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(BACKGROUND).inner_margin(margin))
            .show(ctx, |ui| match self.tab {
                Tab::Broadcast => {
                    egui::ScrollArea::vertical().show(ui, |ui| self.broadcast(ui));
                }
                Tab::Watch => self.watch.show(ui, &self.nick),
                Tab::Diagnostics => {
                    self.diagnostics
                        .show(ui, &self.status, self.watch.streams(), &self.host.log)
                }
            });
        self.watch.show_pip(ctx);
        ctx.request_repaint_after(Duration::from_millis(350));
    }
}

enum HostAction {
    Invite,
    Answer(Uuid, String),
    Remove(Uuid),
    Stop,
}

fn broadcast_stats(ui: &mut egui::Ui, status: &media::BroadcastStatus) {
    let anchor = icon(ui, Icon::Stats, "Estatísticas da sua transmissão", false);
    popup(ui, &anchor, false, |ui| {
        ui.set_min_width(343.0);
        let peers: Vec<_> = status
            .peers
            .iter()
            .filter(|peer| peer.state == "connected")
            .collect();
        let rate = peers.iter().try_fold(0_u32, |total, peer| {
            Some(total.saturating_add(peer.network.kbps?))
        });
        let capture_fps = status
            .metrics
            .map_or_else(|| "—".into(), |sample| sample.capture_fps.to_string());
        let (width, height) = status.source_size;
        let lines = [
            format!("Capturando {width} × {height} · {capture_fps} fps"),
            format!("Enviando para {} · {}", peers.len(), bandwidth(rate)),
            format!(
                "{} · alvo de {} kb/s por espectador",
                if status.automatic {
                    "Automático"
                } else {
                    status.codec
                },
                status.target_kbps
            ),
        ];
        let mut details = Vec::new();
        for peer in peers {
            let short = peer.id.simple().to_string();
            let nick = peer.nick.as_deref().unwrap_or(&short[..8]);
            let rtt = peer
                .network
                .video
                .rtt_ms
                .or(peer.network.audio.rtt_ms)
                .map_or_else(|| "—".into(), |ms| format!("{ms:.0} ms"));
            details.push(format!(
                "{nick} · {} · RTT {rtt}",
                bandwidth(peer.network.kbps)
            ));
        }
        if details.is_empty() {
            details.push("Ninguém está assistindo.".into());
        }
        let report = format!(
            "Sua transmissão · {}\n{}\nPor espectador\n{}",
            status.nick,
            lines.join("\n"),
            details.join("\n")
        );
        stats_header(ui, "Sua transmissão", &report);
        for line in lines {
            ui.label(line);
        }
        ui.separator();
        ui.weak("Por espectador");
        for line in details {
            ui.label(line);
        }
    });
}

fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(10.0)
        .inner_margin(14)
        .stroke(egui::Stroke::new(1.0_f32, BORDER))
}

fn code_edit(ui: &mut egui::Ui, id: &str, value: &mut String, hint: &str) {
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height(86.0)
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(value)
                    .hint_text(hint)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .char_limit(96_000),
            );
        });
}

fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).strong().color(style::CRUST))
        .fill(ACCENT)
        .min_size(Vec2::new(0.0, 30.0))
}

fn display_label(display: &display::Display) -> String {
    if display.system_picker {
        "Escolher pelo seletor do sistema".into()
    } else {
        let primary = if display.primary { " · principal" } else { "" };
        format!(
            "Tela {} · {} × {}{primary}",
            display.id + 1,
            display.width,
            display.height
        )
    }
}

fn peer_state(state: &str) -> &str {
    match state {
        "pending" => "Aguardando resposta",
        "connecting" => "Conectando…",
        "connected" => "Conectado",
        "disconnected" => "Conexão interrompida",
        "failed" => "Falha na conexão",
        _ => state,
    }
}
