mod cues;
mod rooms;
mod style;
mod watch;

use std::{
    future::Future,
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use eframe::egui::{self, Align, Layout, RichText, Vec2};
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    Host, SourceChange, Start, Status, audio, cancel_capture, display, media,
    preferences::{OpusMode, Preferences, Theme, VideoEncoder},
    quality::{Performance, Resolution, VideoProfile},
    signal, start_broadcast, stop_stream,
};

use style::{Icon, bandwidth, icon, palette, popup, stats_header};

enum Event {
    Displays(Vec<display::Display>),
    Sources(Result<Vec<audio::App>>),
    Capture(Result<Uuid>),
    Broadcast(Result<()>),
    Performance(Uuid, Result<(Performance, Option<String>)>),
}

struct Desktop {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    transmit_open: bool,
    settings: Option<Settings>,
    preferences: Preferences,
    managed_stream: Option<Uuid>,
    title: String,
    preview: bool,
    capture_busy: bool,
    screens: Vec<display::Display>,
    screen: usize,
    video: VideoProfile,
    adaptive: bool,
    live_quality: Option<(VideoProfile, bool)>,
    change: Option<SourceChange>,
    nick_input: String,
    per_app: bool,
    sources: Vec<audio::App>,
    source: Option<usize>,
    loading_sources: bool,
    source_error: Option<String>,
    status: Status,
    host_busy: bool,
    host_error: Option<String>,
    rooms: rooms::Rooms,
    startup_invite: Option<String>,
    watch: watch::WatchGrid,
    seen_failure: Option<String>,
    show_failure: bool,
    last_poll: Instant,
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum SettingsTab {
    #[default]
    General,
    Profile,
    Audio,
    Video,
    Interface,
    Performance,
}

struct Settings {
    preferences: Preferences,
    tab: SettingsTab,
    testing: Option<Uuid>,
    test_error: Option<String>,
    log_input: String,
    error: Option<String>,
}

pub fn run(host: Arc<Host>, runtime: Handle, preferences: Preferences) -> Result<()> {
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
            if let Some(gl) = &cc.gl {
                use eframe::glow::{self, HasContext};

                // eframe makes the OpenGL context current before this callback.
                let renderer = unsafe { gl.get_parameter_string(glow::RENDERER) };
                let version = unsafe { gl.get_parameter_string(glow::VERSION) };
                host.log.environment(
                    "interface",
                    format_args!(
                        "OpenGL · GPU={} · versão={}",
                        crate::diagnostics::label(&renderer),
                        crate::diagnostics::label(&version),
                    ),
                );
            }
            style::install(&cc.egui_ctx, preferences.theme);
            let (tx, rx) = mpsc::channel();
            let watch = watch::WatchGrid::new(runtime.clone(), host.log.clone());
            let rooms = rooms::Rooms::new(host.clone(), runtime.clone());
            let startup_invite = host.options.room_invite.clone();
            let app = Desktop {
                host,
                runtime,
                tx,
                rx,
                transmit_open: false,
                settings: None,
                managed_stream: None,
                title: String::new(),
                preview: false,
                capture_busy: false,
                screens: Vec::new(),
                screen: 0,
                video: preferences.recommended(),
                adaptive: true,
                live_quality: None,
                change: None,
                nick_input: String::new(),
                per_app: false,
                preferences,
                sources: Vec::new(),
                source: None,
                loading_sources: false,
                source_error: None,
                status: Status::default(),
                host_busy: false,
                host_error: None,
                rooms,
                startup_invite,
                watch,
                seen_failure: None,
                show_failure: false,
                last_poll: Instant::now(),
            };
            app.refresh_displays(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!("Falha ao abrir a janela do Janjinha: {error}"))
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
        task: impl Future<Output = Result<()>> + Send + 'static,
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
                Event::Performance(token, result) => {
                    if let Some(settings) = self
                        .settings
                        .as_mut()
                        .filter(|settings| settings.testing == Some(token))
                    {
                        settings.testing = None;
                        match result {
                            Ok((performance, warning)) => {
                                settings.preferences.performance = Some(performance);
                                settings.test_error = warning;
                            }
                            Err(error) => settings.test_error = Some(format!("{error:#}")),
                        }
                    }
                }
                Event::Capture(result) => {
                    self.capture_busy = false;
                    match result {
                        Ok(id) => {
                            self.managed_stream = Some(id);
                            if self.change.take().is_none() {
                                self.title.clear();
                            }
                        }
                        Err(error) => self.host_error = Some(format!("{error:#}")),
                    }
                    self.last_poll = Instant::now() - Duration::from_secs(1);
                }
                Event::Broadcast(result) => {
                    self.host_busy = false;
                    if let Err(error) = result {
                        self.host_error = Some(format!("{error:#}"));
                    }
                    self.last_poll = Instant::now() - Duration::from_secs(1);
                }
            }
        }
    }

    fn transmit_window(&mut self, ctx: &egui::Context) {
        let mut open = self.transmit_open;
        egui::Window::new("Transmitir")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(535.0)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(535.0_f32.min((ctx.screen_rect().width() - 36.0).max(260.0)));
                egui::ScrollArea::vertical()
                    .max_height((ctx.screen_rect().height() - 104.0).max(220.0))
                    .show(ui, |ui| self.transmit_content(ui));
            });
        self.transmit_open = open;
    }

    fn transmit_content(&mut self, ui: &mut egui::Ui) {
        let was_selected = self.managed_stream;
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.managed_stream, None, "+ Nova captura");
            for broadcast in &self.status.broadcasts {
                ui.selectable_value(
                    &mut self.managed_stream,
                    Some(broadcast.id),
                    &broadcast.title,
                )
                .on_hover_text(format!("{} · {}", broadcast.source, broadcast.title));
            }
        });
        if self.managed_stream != was_selected {
            self.change = None;
            self.host_error = None;
        }
        ui.separator();
        if self.capture_busy || self.status.starting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    if matches!(self.change, Some(SourceChange::Quality { .. })) {
                        "Aplicando qualidade…"
                    } else {
                        "Preparando a captura…"
                    },
                );
                if self.status.starting && ui.button("Cancelar").clicked() {
                    self.runtime.spawn(cancel_capture(self.host.clone()));
                }
            });
        } else if self.change.is_some() {
            self.capture_settings(ui);
        } else if let Some(status) = self
            .status
            .broadcasts
            .iter()
            .find(|item| Some(item.id) == self.managed_stream)
            .cloned()
        {
            ui.push_id(status.id, |ui| self.active_broadcast(ui, &status));
        } else {
            self.capture_settings(ui);
        }
        if let Some(error) = &self.host_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn capture_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let changing_quality = matches!(self.change, Some(SourceChange::Quality { .. }));
        let use_video =
            !changing_quality && !matches!(self.change, Some(SourceChange::Audio { .. }));
        let use_audio =
            !changing_quality && !matches!(self.change, Some(SourceChange::Video { .. }));
        if use_video {
            self.video_source(ui);
        }
        if self.change.is_none() {
            ui.add(
                egui::TextEdit::singleline(&mut self.title)
                    .hint_text("Nome da transmissão (opcional)")
                    .char_limit(48)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(10.0);
            quality_controls(
                ui,
                &mut self.video,
                &mut self.adaptive,
                self.preferences.recommended(),
            );
            ui.add_space(9.0);
        } else if changing_quality {
            let (video, adaptive) = self.live_quality.as_mut().unwrap();
            quality_controls(ui, video, adaptive, self.preferences.recommended());
            ui.weak(
                "Ao mudar a resolução ou os FPS, os espectadores se reconectam automaticamente.",
            );
        }
        if use_audio {
            self.audio_source(ui);
        }
        let audio = if !use_audio || self.host.options.test_pattern || !self.per_app {
            Some(audio::Source::System)
        } else {
            self.source
                .and_then(|index| self.sources.get(index))
                .cloned()
                .map(audio::Source::Application)
        };
        ui.add_space(8.0);
        if self.change.is_none() {
            ui.checkbox(&mut self.preview, "Mostrar minha transmissão na grade")
                .on_hover_text("A prévia local é silenciosa.");
        }
        ui.horizontal(|ui| {
            let button = match self.change {
                Some(SourceChange::Quality { .. }) => "Aplicar qualidade",
                Some(_) => "Trocar fonte",
                None => "Iniciar transmissão",
            };
            if ui
                .add_enabled(
                    audio.is_some() && (!use_video || !self.screens.is_empty()),
                    primary_button(ui, button),
                )
                .clicked()
            {
                if let Some(audio) = audio {
                    let (video, adaptive) = self
                        .live_quality
                        .filter(|_| changing_quality)
                        .unwrap_or((self.video, self.adaptive));
                    let start = Start {
                        display: self.screen,
                        preset: "720p30".into(),
                        upload_kbps: self
                            .preferences
                            .performance
                            .as_ref()
                            .and_then(|report| report.upload_kbps),
                        nick: self.preferences.nick.clone(),
                        title: self.title.clone(),
                        hardware: Some(self.preferences.hardware),
                        target: self
                            .screens
                            .iter()
                            .find(|screen| screen.id == self.screen)
                            .map(|screen| screen.target),
                        preview: self.preview,
                        custom: Some(video),
                        adaptive,
                        encoder: self.preferences.encoder,
                        opus: self.preferences.opus,
                        change: self.change,
                        audio,
                    };
                    let host = self.host.clone();
                    self.capture_busy = true;
                    self.host_error = None;
                    self.submit(&ctx, async move {
                        Event::Capture(start_broadcast(host, start).await)
                    });
                }
            }
            if self.change.is_some() && ui.button("Voltar").clicked() {
                self.change = None;
            }
        });
    }

    fn video_source(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.label(RichText::new("Fonte de vídeo").strong());
        ui.horizontal_wrapped(|ui| {
            let label = self
                .screens
                .iter()
                .find(|screen| screen.id == self.screen)
                .map_or_else(
                    || "Nenhuma fonte disponível".to_owned(),
                    display::Display::label,
                );
            egui::ComboBox::from_id_salt("screen")
                .width(290.0)
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for screen in &self.screens {
                        ui.selectable_value(&mut self.screen, screen.id, screen.label());
                    }
                });
            if ui.button("Atualizar fontes").clicked() {
                self.refresh_displays(&ctx);
            }
        });
        if self
            .screens
            .iter()
            .any(|screen| screen.id == self.screen && screen.system_picker)
        {
            ui.weak("Escolha uma tela ou janela no seletor do Wayland.");
        }
    }

    fn audio_source(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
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
    }

    fn active_broadcast(&mut self, ui: &mut egui::Ui, status: &media::BroadcastStatus) {
        let stream = status.id;
        let mut preview = status.preview.enabled();
        ui.horizontal(|ui| {
            ui.label(RichText::new(&status.title).strong());
            ui.colored_label(palette(ui.ctx()).accent, "Transmitindo");
            let stats = icon(ui, Icon::Stats, "Estatísticas da transmissão", false);
            popup(ui, &stats, false, |ui| broadcast_stats(ui, status));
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
        if ui
            .checkbox(&mut preview, "Mostrar minha transmissão na grade")
            .changed()
        {
            status.preview.set_enabled(preview);
            self.watch
                .sync_local(ui.ctx(), &self.status.broadcasts, &self.preferences.nick);
        }
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ui.button("Ajustar qualidade").clicked() {
                self.change = Some(SourceChange::Quality { id: stream });
                self.live_quality = Some((status.profile, status.automatic));
            }
            if ui.button("Trocar vídeo").clicked() {
                self.change = Some(SourceChange::Video { id: stream });
                self.refresh_displays(ui.ctx());
            }
            if ui.button("Trocar áudio").clicked() {
                self.change = Some(SourceChange::Audio { id: stream });
                if self.per_app && !self.host.options.test_pattern {
                    self.refresh_sources(ui.ctx());
                }
            }
            if ui
                .add_enabled(!self.host_busy, egui::Button::new("Encerrar transmissão"))
                .clicked()
            {
                self.host_action(ui.ctx(), stop_stream(self.host.clone(), stream));
            }
            if self.host_busy {
                ui.spinner();
            }
        });
        if !status.peers.is_empty() {
            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("Espectadores").strong());
        }
        for peer in &status.peers {
            ui.horizontal_wrapped(|ui| {
                let short = peer.id.simple().to_string();
                ui.label(format!(
                    "{} · {}",
                    peer.nick.as_deref().unwrap_or(&short[..8]),
                    peer_state(peer.state)
                ));
                if ui.small_button("Remover").clicked() {
                    self.rooms.remove_viewer(stream, peer.id);
                }
            });
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if self.last_poll.elapsed() < Duration::from_millis(275) {
            return;
        }
        self.last_poll = Instant::now();
        if let Ok(session) = self.host.session.try_lock() {
            self.status = session.status();
        }
        self.watch
            .sync_local(ctx, &self.status.broadcasts, &self.preferences.nick);
        if self
            .managed_stream
            .is_some_and(|id| !self.status.broadcasts.iter().any(|item| item.id == id))
        {
            self.managed_stream = None;
            self.change = None;
        }
        if self.status.error != self.seen_failure {
            self.seen_failure = self.status.error.clone();
            self.show_failure = self.seen_failure.is_some();
        }
        self.watch.poll(ctx);
    }

    fn identity(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(palette(ctx).background))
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
                    .add_enabled(nick.is_some(), primary_button(ui, "Entrar no Janjinha"))
                    .clicked()
                    || enter
                {
                    if let Some(nick) = nick {
                        self.preferences.nick = nick;
                        if let Err(error) = self.preferences.save() {
                            self.host.log.warn(
                                "perfil",
                                format_args!("Não foi possível salvar o nick · {error}"),
                            );
                        }
                        self.nick_input.clear();
                    }
                }
            });
    }

    fn dock(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("dock")
            .frame(
                egui::Frame::new()
                    .fill(palette(ctx).mantle)
                    .inner_margin(egui::Margin::symmetric(12, 5)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let controls = 4.0 * 28.0 + 5.0 * ui.spacing().item_spacing.x;
                    let side = (ui.available_width() - controls) / 2.0;
                    ui.allocate_ui_with_layout(
                        Vec2::new(side, 28.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(side);
                            ui.add(
                                egui::Label::new(RichText::new(&self.preferences.nick).strong())
                                    .truncate(),
                            );
                        },
                    );
                    let transmit_hint = match self.status.broadcasts.len() {
                        0 => "Transmitir".to_owned(),
                        1 => "Transmitir · 1 ativa".to_owned(),
                        count => format!("Transmitir · {count} ativas"),
                    };
                    if icon(
                        ui,
                        Icon::Broadcast,
                        &transmit_hint,
                        self.transmit_open || !self.status.broadcasts.is_empty(),
                    )
                    .clicked()
                    {
                        self.close_settings(ctx);
                        if !self.rooms.active() {
                            self.rooms.open = true;
                            return;
                        }
                        self.transmit_open = !self.transmit_open;
                        self.rooms.open = false;
                        if self.transmit_open {
                            self.managed_stream = None;
                            self.change = None;
                            self.refresh_displays(ctx);
                            if self.per_app && self.sources.is_empty() && !self.loading_sources {
                                self.refresh_sources(ctx);
                            }
                        }
                    }
                    if icon(ui, Icon::Room, "Sala", self.rooms.open).clicked() {
                        self.transmit_open = false;
                        self.close_settings(ctx);
                        self.rooms.open = !self.rooms.open;
                    }
                    if icon(ui, Icon::Settings, "Configurações", self.settings.is_some()).clicked()
                    {
                        self.transmit_open = false;
                        self.rooms.open = false;
                        self.settings = self.settings.is_none().then(|| Settings {
                            preferences: self.preferences.clone(),
                            tab: SettingsTab::default(),
                            testing: None,
                            test_error: None,
                            log_input: self
                                .preferences
                                .log_directory
                                .as_ref()
                                .map_or_else(String::new, |path| {
                                    path.to_string_lossy().into_owned()
                                }),
                            error: None,
                        });
                        if self.settings.is_none() {
                            style::install(ctx, self.preferences.theme);
                        }
                    }
                    let muted = self.watch.muted_all();
                    if icon(
                        ui,
                        if muted { Icon::Muted } else { Icon::Audio },
                        if muted {
                            "Reativar som das transmissões"
                        } else {
                            "Mutar todas as transmissões"
                        },
                        muted,
                    )
                    .clicked()
                    {
                        self.watch.toggle_mute_all();
                    }
                    if self.rooms.active() {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let copied = ui.id().with("convite-copiado");
                            let recent = ui
                                .data(|data| data.get_temp::<Instant>(copied))
                                .is_some_and(|time| time.elapsed() < Duration::from_secs(2));
                            let label = if recent {
                                "Convite copiado"
                            } else {
                                "Copiar convite"
                            };
                            let invite = icon(ui, Icon::Send, label, recent);
                            let mut legacy = false;
                            invite.context_menu(|ui| {
                                if ui.button("Copiar convite para versões antigas").clicked() {
                                    legacy = true;
                                    ui.close_menu();
                                }
                            });
                            if (invite.clicked() || legacy) && self.rooms.copy_invite(ctx, legacy) {
                                ui.data_mut(|data| data.insert_temp(copied, Instant::now()));
                            }
                            if recent {
                                ui.weak("Convite copiado");
                            }
                        });
                    }
                });
            });
    }

    fn close_settings(&mut self, ctx: &egui::Context) {
        if self.settings.take().is_some() {
            style::install(ctx, self.preferences.theme);
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        let mut open = true;
        let mut saved = false;
        let mut test = None;
        egui::Window::new("Configurações")
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(485.0)
            .show(ctx, |ui| {
                ui.set_width(485.0_f32.min((ctx.screen_rect().width() - 36.0).max(250.0)));
                ui.horizontal_wrapped(|ui| {
                    for (tab, label) in [
                        (SettingsTab::General, "Geral"), (SettingsTab::Profile, "Perfil"), (SettingsTab::Audio, "Áudio"),
                        (SettingsTab::Video, "Vídeo"), (SettingsTab::Interface, "Interface"),
                        (SettingsTab::Performance, "Desempenho"),
                    ] { ui.selectable_value(&mut settings.tab, tab, label); }
                });
                ui.separator();
                match settings.tab {
                    SettingsTab::General => {
                        ui.checkbox(&mut settings.preferences.auto_watch, "Entrar automaticamente nas transmissões da sala");
                        ui.checkbox(&mut settings.preferences.room_sounds, "Sons de entrada e saída");
                        ui.separator();
                        ui.label(RichText::new("Pasta de logs").strong());
                        if let Some(path) = self.host.log.directory() {
                            let path = path.to_string_lossy();
                            ui.horizontal_wrapped(|ui| {
                                ui.label(path.as_ref());
                                if ui.small_button("Copiar caminho").clicked() { ctx.copy_text(path.into_owned()); }
                            });
                        } else {
                            ui.colored_label(ui.visuals().error_fg_color, "Gravação em arquivo indisponível.");
                        }
                        ui.add(egui::TextEdit::singleline(&mut settings.log_input)
                            .hint_text("Pasta padrão").desired_width(f32::INFINITY));
                        if ui.small_button("Usar pasta padrão").clicked() { settings.log_input.clear(); }
                    }
                    SettingsTab::Profile => {
                        ui.label(RichText::new("Nick").strong());
                        ui.add(egui::TextEdit::singleline(&mut settings.preferences.nick)
                            .char_limit(24).desired_width(280.0));
                    }
                    SettingsTab::Audio => {
                        ui.label(RichText::new("Opus · 48 kHz").strong());
                        let opus = &mut settings.preferences.opus;
                        ui.horizontal_wrapped(|ui| {
                            ui.radio_value(&mut opus.mode, OpusMode::Music, "Mídia");
                            ui.radio_value(&mut opus.mode, OpusMode::Voice, "Voz");
                        });
                        ui.add(egui::Slider::new(&mut opus.kbps, 24..=256).suffix(" kb/s").text("Bitrate de áudio"));
                        ui.checkbox(&mut opus.stereo, "Som estéreo");
                        ui.checkbox(&mut opus.fec, "Correção de perda de pacotes (FEC)");
                        ui.checkbox(&mut opus.dtx, "Reduzir envio em silêncio (DTX)");
                    }
                    SettingsTab::Video => {
                        ui.label(RichText::new("Codificador de vídeo").strong());
                        egui::ComboBox::from_id_salt("video-codec").selected_text(settings.preferences.encoder.label()).show_ui(ui, |ui| {
                            for option in VideoEncoder::ALL { ui.selectable_value(&mut settings.preferences.encoder, option, option.label()); }
                        });
                        ui.add_enabled(settings.preferences.encoder == VideoEncoder::Automatic,
                            egui::Checkbox::new(&mut settings.preferences.hardware, "Preferir aceleração de hardware"));
                        ui.weak(if cfg!(target_os = "linux") {
                            "Automático usa H.264 por VA-API quando disponível e VP8 nos demais casos."
                        } else {
                            "Automático usa H.264 por Media Foundation quando disponível e VP8 nos demais casos."
                        });
                    }
                    SettingsTab::Interface => {
                        ui.label(RichText::new("Tema").strong());
                        let theme = settings.preferences.theme;
                        egui::ComboBox::from_id_salt("theme").selected_text(theme.label()).show_ui(ui, |ui| {
                            for option in Theme::ALL { ui.selectable_value(&mut settings.preferences.theme, option, option.label()); }
                        });
                        if theme != settings.preferences.theme { style::install(ctx, settings.preferences.theme); }
                    }
                    SettingsTab::Performance => {
                        if ui.add_enabled(settings.testing.is_none(), primary_button(ui, "Testar desempenho"))
                            .on_hover_text("Mede a codificação de vídeo local e envia até 3 MB ao teste público de upload.").clicked() {
                            let token = Uuid::new_v4();
                            settings.testing = Some(token);
                            settings.test_error = None;
                            test = Some((token, settings.preferences.encoder, settings.preferences.hardware));
                        }
                        if settings.testing.is_some() {
                            ui.horizontal(|ui| { ui.spinner(); ui.label("Medindo upload e codificação…"); });
                        }
                        if let Some(report) = &settings.preferences.performance {
                            ui.label(format!("Upload · {}", bandwidth(report.upload_kbps)));
                            ui.label(format!("{} núcleos disponíveis · {} · {} fps a 1080p no teste",
                                report.threads, report.encoder, report.encoder_fps));
                        }
                        let video = settings.preferences.recommended();
                        ui.label(format!("Recomendação · {} · {} fps · {} kb/s", video.resolution.label(), video.fps, video.kbps));
                        if let Some(error) = &settings.test_error { ui.colored_label(ui.visuals().warn_fg_color, error); }
                    }
                }
                ui.separator();
                if ui.add_enabled(settings.testing.is_none(), primary_button(ui, "Salvar")).clicked() {
                    let Some(nick) = signal::nickname(&settings.preferences.nick) else {
                        settings.error = Some("Informe um nick para salvar o perfil.".into());
                        return;
                    };
                    settings.preferences.nick = nick;
                    settings.preferences.log_directory = (!settings.log_input.trim().is_empty())
                        .then(|| PathBuf::from(settings.log_input.trim()));
                    let change = if self.preferences.log_directory != settings.preferences.log_directory
                        || self.host.log.directory().is_none() {
                        self.host.log.change_directory(settings.preferences.log_directory.as_deref())
                    } else { Ok(()) };
                    match change {
                        Ok(()) => {
                            let recommendation_changed = self.preferences.performance != settings.preferences.performance;
                            self.preferences = settings.preferences.clone();
                            if recommendation_changed { self.video = self.preferences.recommended(); }
                            match self.preferences.save() {
                                Ok(()) => saved = true,
                                Err(error) => {
                                    let message = format!("Configurações aplicadas à sessão. Falha ao salvar no disco · {error}");
                                    self.host.log.warn("configurações", &message);
                                    settings.error = Some(message);
                                }
                            }
                        }
                        Err(error) => settings.error = Some(format!("Falha ao abrir a pasta de logs · {error}")),
                    }
                }
                if let Some(error) = &settings.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            });
        if let Some((token, encoder, hardware)) = test {
            self.submit(ctx, async move {
                let result =
                    tokio::task::spawn_blocking(move || media::test_performance(encoder, hardware))
                        .await
                        .map_err(Into::into)
                        .and_then(|result| result);
                Event::Performance(token, result)
            });
        }
        if saved || !open {
            self.close_settings(ctx);
        }
    }
}

impl eframe::App for Desktop {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.events();
        if self.preferences.nick.is_empty() {
            self.identity(ctx);
            return;
        }
        if let Some(link) = self.startup_invite.take() {
            self.rooms.open_invite(ctx, &self.preferences.nick, link);
        }
        self.poll(ctx);
        self.watch.update(ctx);
        self.rooms.sync(
            ctx,
            &self.status,
            &mut self.watch,
            &self.preferences.nick,
            self.preferences.auto_watch,
            self.preferences.room_sounds,
        );
        if !self.rooms.active() {
            self.transmit_open = false;
        }
        if !self.watch.fullscreen() {
            self.dock(ctx);
            if let Some(error) = self.seen_failure.as_ref().filter(|_| self.show_failure) {
                egui::TopBottomPanel::bottom("capture-error").show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if icon(ui, Icon::Close, "Dispensar aviso", false).clicked() {
                            self.show_failure = false;
                        }
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    });
                });
            }
        }
        let margin = if self.watch.fullscreen() { 0 } else { 10 };
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette(ctx).background)
                    .inner_margin(margin),
            )
            .show(ctx, |ui| {
                if self.rooms.active() {
                    if !self.watch.fullscreen() {
                        self.rooms.header(ui);
                        ui.separator();
                    }
                    self.watch.show(ui);
                } else if !self.rooms.open {
                    let rect = egui::Rect::from_center_size(
                        ui.available_rect_before_wrap().center(),
                        Vec2::new(232.0, 34.0),
                    );
                    if ui
                        .put(rect, primary_button(ui, "Criar ou entrar em uma sala"))
                        .clicked()
                    {
                        self.close_settings(ctx);
                        self.rooms.open = true;
                    }
                }
            });
        self.watch.show_pip(ctx);
        self.rooms
            .dialog(ctx, &self.preferences.nick, &mut self.watch);
        if self.transmit_open {
            self.transmit_window(ctx);
        }
        self.settings_window(ctx);
        ctx.request_repaint_after(Duration::from_millis(300));
    }
}

fn quality_controls(
    ui: &mut egui::Ui,
    video: &mut VideoProfile,
    adaptive: &mut bool,
    recommended: VideoProfile,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Resolução");
        egui::ComboBox::from_id_salt("resolution")
            .selected_text(video.resolution.label())
            .show_ui(ui, |ui| {
                for option in Resolution::ALL {
                    ui.selectable_value(&mut video.resolution, option, option.label());
                }
            });
        ui.add(
            egui::DragValue::new(&mut video.fps)
                .range(5..=60)
                .suffix(" fps"),
        );
        ui.add(
            egui::DragValue::new(&mut video.kbps)
                .range(420..=30_000)
                .speed(50)
                .suffix(" kb/s"),
        )
        .on_hover_text("Bitrate de vídeo");
    });
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("Usar recomendação").clicked() {
            *video = recommended;
        }
        ui.checkbox(adaptive, "Ajustar bitrate automaticamente");
    });
}

pub(super) fn broadcast_stats(ui: &mut egui::Ui, status: &media::BroadcastStatus) {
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
        let loss = peer.network.video.fraction_lost.map_or_else(
            || "—".into(),
            |fraction| format!("{:.1}%", fraction * 100.0),
        );
        details.push(format!(
            "{nick} · {} · RTT {rtt} · perda de vídeo {loss}",
            bandwidth(peer.network.kbps)
        ));
    }
    if details.is_empty() {
        details.push("Ninguém está assistindo.".into());
    }
    let report = format!(
        "{} · {}\n{}\nPor espectador\n{}",
        status.nick,
        status.title,
        lines.join("\n"),
        details.join("\n")
    );
    stats_header(ui, &status.title, &report);
    for line in lines {
        ui.label(line);
    }
    ui.separator();
    ui.weak("Por espectador");
    for line in details {
        ui.label(line);
    }
}

fn card(ui: &egui::Ui) -> egui::Frame {
    let p = palette(ui.ctx());
    egui::Frame::new()
        .fill(p.surface)
        .corner_radius(10.0)
        .inner_margin(14)
        .stroke(egui::Stroke::new(1.0_f32, p.border))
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

fn primary_button<'a>(ui: &egui::Ui, label: &'a str) -> egui::Button<'a> {
    let p = palette(ui.ctx());
    egui::Button::new(RichText::new(label).strong().color(p.primary_text))
        .fill(p.accent)
        .min_size(Vec2::new(0.0, 30.0))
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
