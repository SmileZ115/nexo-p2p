mod activity;
mod avatar;
mod cues;
mod profile_ui;
mod rooms;
mod style;
mod watch;
mod window;

use std::{
    fs,
    future::Future,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use eframe::egui::{self, Align, Layout, RichText, Vec2};
use futures_util::StreamExt;
use gst::prelude::DeviceMonitorExt;
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::{
    Capture, Host, SourceChange, Start, Status, audio, camera, cancel_capture, display, media,
    preferences::{OpusMode, Preferences, Theme, VideoEncoder},
    profile::{AvatarFrame, BIO_LIMIT, Nameplate, NickEffect, NickFont},
    quality::{self, Performance},
    signal, start_broadcast, stop_stream,
};

use style::{Icon, bandwidth, icon, palette, popup, stats_header};

enum Event {
    ProfileImage(Option<Uuid>, avatar::ImageKind, Result<Option<Vec<u8>>>),
    Displays(Vec<display::Display>),
    VideoPrepared(Result<Capture>),
    CameraAvailable(bool),
    Sources(Result<Vec<audio::App>>),
    Capture(Result<Uuid>),
    Broadcast(Result<()>),
    Performance(Result<Performance>),
    Upload(Result<u32>),
    Report(Result<PathBuf>),
    ReportSubmitted(Result<crate::report::Submitted>),
}

struct Desktop {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    transmit_open: bool,
    settings: Option<Settings>,
    report: Option<PathBuf>,
    report_message: String,
    report_error: Option<String>,
    preparing_report: bool,
    submitting_report: bool,
    created_issue: Option<String>,
    preferences: Preferences,
    capture_kind: display::Kind,
    camera_available: bool,
    upload_kbps: Option<u32>,
    capture_busy: bool,
    screens: Vec<display::Display>,
    screen: usize,
    prepared_video: Option<Capture>,
    camera_effects: camera::Effects,
    change: Option<SourceChange>,
    nick_input: String,
    avatar_loading: bool,
    avatar_error: Option<String>,
    avatar_texture: avatar::ImageCache,
    activity: activity::Activity,
    #[cfg(any(windows, target_os = "linux"))]
    window_corners: window::NativeCorners,
    sound: AudioChoice,
    sources: Vec<audio::App>,
    source_icons: Vec<Option<egui::TextureHandle>>,
    selected_sources: Vec<bool>,
    loading_sources: bool,
    last_source_refresh: Instant,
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioChoice {
    Off,
    System,
    Application,
}

struct Settings {
    id: Uuid,
    preferences: Preferences,
    tab: SettingsTab,
    log_input: String,
    error: Option<String>,
}

pub fn run(host: Arc<Host>, runtime: Handle, preferences: Preferences) -> Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_app_id("io.github.SmileZ115.Janjinha")
        .with_inner_size([1190.0, 750.0])
        .with_min_inner_size([620.0, 490.0])
        .with_decorations(false)
        .with_transparent(!cfg!(windows));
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
            profile_ui::install_fonts(&cc.egui_ctx);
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
                report: None,
                report_message: String::new(),
                report_error: None,
                preparing_report: false,
                submitting_report: false,
                created_issue: None,
                capture_kind: display::Kind::Screen,
                camera_available: false,
                upload_kbps: preferences
                    .performance
                    .as_ref()
                    .and_then(|report| report.upload_kbps),
                capture_busy: false,
                screens: Vec::new(),
                screen: 0,
                prepared_video: None,
                camera_effects: camera::Effects::default(),
                change: None,
                nick_input: String::new(),
                avatar_loading: false,
                avatar_error: None,
                avatar_texture: avatar::ImageCache::default(),
                activity: activity::Activity::load(),
                #[cfg(any(windows, target_os = "linux"))]
                window_corners: window::NativeCorners::default(),
                sound: AudioChoice::System,
                preferences,
                sources: Vec::new(),
                source_icons: Vec::new(),
                selected_sources: Vec::new(),
                loading_sources: false,
                last_source_refresh: Instant::now() - Duration::from_secs(10),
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
            app.test_performance(&cc.egui_ctx);
            app.monitor_cameras(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!("Falha ao abrir a janela do Janjinha: {error}"))
}

impl Desktop {
    fn title_bar(&self, ctx: &egui::Context) {
        let p = palette(ctx);
        egui::TopBottomPanel::top("janjinha-title-bar")
            .show_separator_line(false)
            .exact_height(36.0)
            .frame(
                egui::Frame::new()
                    .fill(p.mantle)
                    .stroke(egui::Stroke::new(1.0_f32, p.border))
                    .corner_radius(egui::CornerRadius {
                        nw: window::corners(ctx),
                        ne: window::corners(ctx),
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(7, 4)),
            )
            .show(ctx, |ui| {
                let bar = ui.max_rect();
                let drag = egui::Rect::from_min_max(
                    bar.min,
                    egui::pos2(bar.right() - 102.0, bar.bottom()),
                );
                let response = ui.interact(
                    drag,
                    ui.id().with("window-drag"),
                    egui::Sense::click_and_drag(),
                );
                let maximized = ctx.input(|input| input.viewport().maximized.unwrap_or(false));
                if response.drag_started() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if response.double_clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                ui.painter().text(
                    bar.center(),
                    egui::Align2::CENTER_CENTER,
                    "Janjinha",
                    egui::FontId::proportional(14.0),
                    p.text,
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if icon(ui, Icon::Close, "Fechar", false).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    if icon(
                        ui,
                        if maximized {
                            Icon::WindowRestore
                        } else {
                            Icon::WindowMaximize
                        },
                        if maximized {
                            "Restaurar janela"
                        } else {
                            "Maximizar janela"
                        },
                        false,
                    )
                    .clicked()
                    {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                    }
                    if icon(ui, Icon::Minimize, "Minimizar janela", false).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                });
            });
    }

    fn submit(&self, ctx: &egui::Context, task: impl Future<Output = Event> + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.runtime.spawn(async move {
            let _ = tx.send(task.await);
            ctx.request_repaint();
        });
    }

    fn monitor_cameras(&self, ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let mut quit = self.host.exit.subscribe();
        self.runtime.spawn(async move {
            let Ok(Some(monitor)) = tokio::task::spawn_blocking(camera::start_monitor).await else {
                return;
            };
            let bus = monitor.bus();
            let mut changes = bus.stream_filtered(&[
                gst::MessageType::DeviceAdded,
                gst::MessageType::DeviceRemoved,
                gst::MessageType::DeviceChanged,
            ]);
            let mut previous = None;
            loop {
                let available = !camera::monitored_devices(&monitor).is_empty();
                if previous != Some(available) {
                    if tx.send(Event::CameraAvailable(available)).is_err() {
                        break;
                    }
                    previous = Some(available);
                    ctx.request_repaint();
                }
                tokio::select! {
                    _ = quit.changed() => break,
                    message = changes.next() => if message.is_none() { break; },
                }
            }
            monitor.stop();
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
        self.last_source_refresh = Instant::now();
        self.source_error = None;
        let log = self.host.log.clone();
        self.submit(ctx, async move {
            Event::Sources(
                tokio::task::spawn_blocking(move || {
                    let started = Instant::now();
                    let result = audio::applications();
                    log.info(
                        "áudio",
                        format_args!(
                            "Fontes consultadas em {} ms · aplicativos={}",
                            started.elapsed().as_millis(),
                            result.as_ref().map_or(0, Vec::len),
                        ),
                    );
                    result
                })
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

    fn events(&mut self, ctx: &egui::Context) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                Event::ProfileImage(target, kind, result) => {
                    self.avatar_loading = false;
                    let update =
                        |photo: &mut Option<Vec<u8>>, error: &mut Option<String>| match result {
                            Ok(Some(new_photo)) => {
                                *photo = Some(new_photo);
                                *error = None;
                            }
                            Ok(None) => {}
                            Err(failure) => *error = Some(failure.to_string()),
                        };
                    if let Some(id) = target {
                        if let Some(settings) =
                            self.settings.as_mut().filter(|settings| settings.id == id)
                        {
                            let image = match kind {
                                avatar::ImageKind::Avatar => &mut settings.preferences.avatar,
                                avatar::ImageKind::Banner => &mut settings.preferences.banner,
                            };
                            update(image, &mut settings.error);
                        }
                    } else if self.preferences.nick.is_empty() {
                        update(&mut self.preferences.avatar, &mut self.avatar_error);
                    }
                }
                Event::Displays(displays) => {
                    self.screens = displays;
                    if !self.screens.iter().any(|display| display.id == self.screen) {
                        self.screen = self.screens.first().map_or(0, |display| display.id);
                    }
                    if self.transmit_open
                        && !self.capture_busy
                        && self.prepared_video.is_none()
                        && !matches!(self.change, Some(SourceChange::Audio { .. }))
                        && self.screens.iter().any(|screen| {
                            screen.system_picker && screen.target.supports(self.capture_kind)
                        })
                    {
                        self.prepare_video(ctx);
                    }
                }
                Event::VideoPrepared(result) => {
                    self.capture_busy = false;
                    if !self.transmit_open {
                        continue;
                    }
                    match result {
                        Ok(capture) => self.prepared_video = Some(capture),
                        Err(error) => self.host_error = Some(format!("{error:#}")),
                    }
                }
                Event::CameraAvailable(available) => {
                    self.camera_available = available;
                    self.watch.set_camera_available(available);
                }
                Event::Sources(result) => {
                    self.loading_sources = false;
                    match result {
                        Ok(sources) => {
                            let unchanged = self.sources.len() == sources.len()
                                && self.sources.iter().zip(&sources).all(|(old, new)| {
                                    old.key == new.key
                                        && old.label == new.label
                                        && old.icon == new.icon
                                });
                            let selected: Vec<_> = self
                                .sources
                                .iter()
                                .zip(&self.selected_sources)
                                .filter_map(|(source, selected)| {
                                    selected.then_some(source.key.as_str())
                                })
                                .collect();
                            self.selected_sources = sources
                                .iter()
                                .map(|source| selected.contains(&source.key.as_str()))
                                .collect();
                            if !unchanged {
                                self.source_icons = sources
                                    .iter()
                                    .map(|source| load_source_icon(ctx, source))
                                    .collect();
                            }
                            self.sources = sources;
                        }
                        Err(error) => {
                            self.sources.clear();
                            self.source_icons.clear();
                            self.selected_sources.clear();
                            self.source_error = Some(format!("{error:#}"));
                            self.host.log.warn(
                                "áudio",
                                format_args!("Lista de aplicativos indisponível · {error:#}"),
                            );
                        }
                    }
                }
                Event::Performance(result) => match result {
                    Ok(mut report) => {
                        self.host.log.info(
                            "desempenho",
                            format_args!(
                                "Teste inicial · encoder={} · {} fps a 1080p · núcleos={}",
                                report.encoder, report.encoder_fps, report.threads
                            ),
                        );
                        report.upload_kbps = self.upload_kbps;
                        self.preferences.performance = Some(report);
                        self.cache_performance();
                    }
                    Err(error) => self.host.log.warn(
                        "desempenho",
                        format_args!("Falha no teste de codificação · {error:#}"),
                    ),
                },
                Event::Upload(result) => match result {
                    Ok(kbps) => {
                        self.upload_kbps = Some(kbps);
                        self.host.log.info(
                            "desempenho",
                            format_args!("Teste inicial · upload={kbps} kb/s"),
                        );
                        if let Some(report) = self.preferences.performance.as_mut() {
                            report.upload_kbps = Some(kbps);
                            self.cache_performance();
                        }
                    }
                    Err(error) => self.host.log.warn(
                        "desempenho",
                        format_args!("Falha no teste de upload · {error:#}"),
                    ),
                },
                Event::Report(result) => {
                    self.preparing_report = false;
                    match result {
                        Ok(path) => {
                            self.report = Some(path);
                            self.report_message.clear();
                            self.report_error = None;
                            self.created_issue = None;
                        }
                        Err(error) => {
                            let message = format!("Falha ao preparar o relatório · {error:#}");
                            self.host.log.warn("relatório", &message);
                            if let Some(settings) = &mut self.settings {
                                settings.error = Some(message);
                            }
                        }
                    }
                }
                Event::ReportSubmitted(result) => {
                    self.submitting_report = false;
                    match result {
                        Ok(submitted) => {
                            self.report_error = None;
                            self.created_issue = Some(submitted.issue_url.clone());
                            self.host.log.info(
                                "relatório",
                                format_args!(
                                    "Issue criada pela API{}",
                                    submitted
                                        .issue_number
                                        .map_or_else(String::new, |number| format!(
                                            " · número={number}"
                                        )),
                                ),
                            );
                        }
                        Err(error) => {
                            let message = format!("Falha ao enviar o relatório · {error:#}");
                            self.host.log.warn("relatório", &message);
                            self.report_error = Some(message);
                        }
                    }
                }
                Event::Capture(result) => {
                    self.capture_busy = false;
                    match result {
                        Ok(_) => {
                            self.transmit_open = false;
                            self.change = None;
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

    fn test_performance(&self, ctx: &egui::Context) {
        let (encoder, hardware) = (self.preferences.encoder, self.preferences.hardware);
        self.submit(ctx, async move {
            Event::Performance(
                tokio::task::spawn_blocking(move || media::test_performance(encoder, hardware))
                    .await
                    .map_err(Into::into)
                    .and_then(|result| result),
            )
        });
        if !self.host.options.lan && !self.host.options.test_pattern {
            self.submit(ctx, async {
                Event::Upload(
                    tokio::task::spawn_blocking(quality::measure_upload)
                        .await
                        .map_err(Into::into)
                        .and_then(|result| result),
                )
            });
        }
    }

    fn cache_performance(&mut self) {
        if let Some(settings) = &mut self.settings {
            settings.preferences.performance = self.preferences.performance.clone();
        }
        if let Err(error) = self.preferences.save() {
            self.host.log.warn(
                "desempenho",
                format_args!("Falha ao salvar o resultado do teste · {error}"),
            );
        }
    }

    fn open_capture(
        &mut self,
        ctx: &egui::Context,
        kind: display::Kind,
        change: Option<SourceChange>,
    ) {
        self.close_settings(ctx);
        self.host_error = None;
        self.transmit_open = true;
        self.prepared_video = None;
        self.capture_kind = kind;
        self.change = change;
        if matches!(change, Some(SourceChange::Audio { .. })) {
            self.sound = if self.status.broadcasts.iter().any(|status| {
                Some(status.id) == change.map(SourceChange::id) && status.audio_enabled
            }) {
                AudioChoice::System
            } else {
                AudioChoice::Off
            };
        } else {
            self.screen = usize::MAX;
            self.screens.clear();
            self.refresh_displays(ctx);
        }
    }

    fn transmit_window(&mut self, ctx: &egui::Context) {
        let mut open = self.transmit_open;
        let title = match self.change {
            Some(SourceChange::Audio { .. }) => "Trocar áudio",
            Some(SourceChange::Video { .. }) => "Trocar vídeo",
            _ if self.prepared_video.is_some() => "Escolher áudio da transmissão",
            _ => self.capture_kind.action(),
        };
        egui::Window::new(title)
            .id(egui::Id::new("transmit-dialog"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(465.0_f32.min((ctx.screen_rect().width() - 36.0).max(260.0)));
                self.transmit_content(ui);
            });
        self.transmit_open = open;
        if !open {
            self.prepared_video = None;
        }
    }

    fn transmit_content(&mut self, ui: &mut egui::Ui) {
        if self.capture_busy || self.status.starting {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Preparando a captura…");
                if self.status.starting && ui.button("Cancelar").clicked() {
                    self.runtime.spawn(cancel_capture(self.host.clone()));
                }
            });
        } else {
            self.capture_settings(ui);
        }
        if let Some(error) = &self.host_error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
    }

    fn capture_settings(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let use_video = !matches!(self.change, Some(SourceChange::Audio { .. }));
        let use_audio = !matches!(self.change, Some(SourceChange::Video { .. }));
        let screens = self
            .screens
            .iter()
            .filter(|screen| screen.target.supports(self.capture_kind));
        if !screens.clone().any(|screen| screen.id == self.screen) {
            self.screen = screens
                .clone()
                .next()
                .map_or(usize::MAX, |screen| screen.id);
        }
        let target = screens
            .clone()
            .find(|screen| screen.id == self.screen)
            .map(|screen| screen.target);
        if use_video && self.prepared_video.is_none() {
            self.video_source(ui);
            if ui
                .add_enabled(target.is_some(), primary_button(ui, "Selecionar fonte"))
                .clicked()
            {
                self.prepare_video(&ctx);
            }
            return;
        }
        if use_video && self.capture_kind == display::Kind::Camera {
            ui.collapsing("Efeitos da webcam", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Rotação");
                    egui::ComboBox::from_id_salt("camera-rotation")
                        .selected_text(self.camera_effects.rotation.label())
                        .show_ui(ui, |ui| {
                            for rotation in camera::Rotation::ALL {
                                ui.selectable_value(
                                    &mut self.camera_effects.rotation,
                                    rotation,
                                    rotation.label(),
                                );
                            }
                        });
                });
                ui.checkbox(&mut self.camera_effects.mirror, "Espelhar");
                ui.checkbox(&mut self.camera_effects.monochrome, "Preto e branco");
                ui.add(
                    egui::Slider::new(&mut self.camera_effects.brightness, -0.5..=0.5)
                        .text("Brilho"),
                );
            });
        }
        if use_audio {
            self.audio_source(ui);
            if use_video && ui.button("Trocar fonte de vídeo").clicked() {
                self.prepared_video = None;
                self.host_error = None;
                if self
                    .screens
                    .iter()
                    .any(|screen| screen.system_picker && screen.target.supports(self.capture_kind))
                {
                    self.prepare_video(&ctx);
                }
                return;
            }
        }
        let audio = match self.sound {
            AudioChoice::Application if use_audio => {
                let selected = self
                    .sources
                    .iter()
                    .zip(&self.selected_sources)
                    .filter_map(|(source, selected)| selected.then_some(source.clone()))
                    .collect::<Vec<_>>();
                (!selected.is_empty()).then_some(audio::Source::Applications(selected))
            }
            _ => Some(audio::Source::System),
        };
        ui.add_space(8.0);
        let button = if self.change.is_some() {
            "Trocar fonte"
        } else {
            "Iniciar transmissão"
        };
        if ui
            .add_enabled(audio.is_some(), primary_button(ui, button))
            .clicked()
            && let Some(audio) = audio
        {
            let start = Start {
                display: self.screen,
                preset: "auto".into(),
                upload_kbps: if self.host.options.lan {
                    None
                } else {
                    self.upload_kbps
                },
                performance: self.preferences.performance.clone(),
                nick: self.preferences.nick.clone(),
                title: String::new(),
                hardware: Some(self.preferences.hardware),
                target,
                kind: Some(self.capture_kind),
                preview: true,
                custom: None,
                adaptive: false,
                encoder: self.preferences.encoder,
                opus: self.preferences.opus,
                change: self.change,
                sound: self.sound != AudioChoice::Off,
                audio,
                prepared: self.prepared_video.take(),
                camera_effects: self.camera_effects,
            };
            let host = self.host.clone();
            self.capture_busy = true;
            self.host_error = None;
            self.submit(&ctx, async move {
                Event::Capture(start_broadcast(host, start).await)
            });
        }
    }

    fn prepare_video(&mut self, ctx: &egui::Context) {
        let kind = self.capture_kind;
        let Some(display) = self
            .screens
            .iter()
            .find(|screen| {
                screen.target.supports(kind) && (screen.id == self.screen || screen.system_picker)
            })
            .cloned()
        else {
            return;
        };
        self.capture_busy = true;
        self.host_error = None;
        let log = self.host.log.clone();
        self.submit(ctx, async move {
            let result = tokio::time::timeout(
                Duration::from_secs(120),
                Capture::prepare(display, Some(kind), &log),
            )
            .await
            .context("O seletor de vídeo não respondeu a tempo.")
            .and_then(|result| result);
            Event::VideoPrepared(result)
        });
    }

    fn video_source(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self
            .screens
            .iter()
            .any(|screen| screen.system_picker && screen.target.supports(self.capture_kind))
        {
            return;
        }
        ui.label(RichText::new("Fonte de vídeo").strong());
        ui.horizontal_wrapped(|ui| {
            let label = self
                .screens
                .iter()
                .find(|screen| screen.id == self.screen)
                .map_or_else(
                    || "Nenhuma fonte disponível".to_owned(),
                    |display| display.label(self.capture_kind),
                );
            egui::ComboBox::from_id_salt("screen")
                .width(290.0)
                .selected_text(label)
                .show_ui(ui, |ui| {
                    for screen in self
                        .screens
                        .iter()
                        .filter(|screen| screen.target.supports(self.capture_kind))
                    {
                        ui.selectable_value(
                            &mut self.screen,
                            screen.id,
                            screen.label(self.capture_kind),
                        );
                    }
                });
            if ui.button("Atualizar fontes").clicked() {
                self.refresh_displays(&ctx);
            }
        });
    }

    fn audio_source(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.label(RichText::new("Fonte de áudio").strong());
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.sound, AudioChoice::Off, "Sem áudio");
            if self.host.options.test_pattern {
                ui.radio_value(&mut self.sound, AudioChoice::System, "Tom estéreo de teste");
                return;
            }
            ui.radio_value(&mut self.sound, AudioChoice::System, "Sistema inteiro");
            if ui
                .radio_value(
                    &mut self.sound,
                    AudioChoice::Application,
                    "Aplicativos específicos",
                )
                .changed()
                && !self.loading_sources
            {
                self.refresh_sources(&ctx);
            }
        });
        if self.sound == AudioChoice::Application {
            egui::Frame::new()
                .fill(palette(ui.ctx()).mantle)
                .stroke(egui::Stroke::new(1.0_f32, palette(ui.ctx()).border))
                .corner_radius(7.0)
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_min_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(170.0)
                        .show(ui, |ui| {
                            if self.sources.is_empty() && !self.loading_sources {
                                ui.weak("Nenhum aplicativo com áudio foi detectado.");
                            }
                            for (index, source) in self.sources.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    if let Some(texture) =
                                        self.source_icons.get(index).and_then(Option::as_ref)
                                    {
                                        ui.image((texture.id(), Vec2::splat(20.0)));
                                    } else {
                                        let (rect, _) = ui.allocate_exact_size(
                                            Vec2::splat(20.0),
                                            egui::Sense::hover(),
                                        );
                                        let p = palette(ui.ctx());
                                        ui.painter().rect_filled(rect.shrink(1.0), 5.0, p.surface);
                                        if let Some(initial) = source.label.chars().next() {
                                            ui.painter().text(
                                                rect.center(),
                                                egui::Align2::CENTER_CENTER,
                                                initial.to_uppercase().to_string(),
                                                egui::FontId::proportional(12.0),
                                                p.text,
                                            );
                                        }
                                    }
                                    if let Some(selected) = self.selected_sources.get_mut(index) {
                                        ui.checkbox(selected, &source.label);
                                    }
                                });
                            }
                        });
                });
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!self.loading_sources, egui::Button::new("Atualizar agora"))
                    .clicked()
                {
                    self.refresh_sources(&ctx);
                }
                if self.loading_sources {
                    ui.spinner();
                } else {
                    ui.weak("Lista atualizada automaticamente");
                }
            });
            if let Some(error) = &self.source_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            } else if cfg!(target_os = "linux") {
                ui.weak("Marque todos os aplicativos que devem entrar na transmissão. Uma seleção permanece ativa durante pausas e trocas de mídia.");
            } else {
                ui.weak("Abra a janela do aplicativo que você quer compartilhar.");
            }
        }
    }

    fn local_actions(&mut self, ctx: &egui::Context) {
        for action in self.watch.take_local_actions() {
            match action {
                watch::LocalAction::Audio(id) => {
                    self.open_capture(ctx, display::Kind::Screen, Some(SourceChange::Audio { id }))
                }
                watch::LocalAction::Video(id, kind) => {
                    self.open_capture(ctx, kind, Some(SourceChange::Video { id }))
                }
                watch::LocalAction::Quality(id, profile) if !self.capture_busy => {
                    let start = Start {
                        preset: "auto".into(),
                        upload_kbps: self.upload_kbps,
                        custom: profile,
                        change: Some(SourceChange::Quality { id }),
                        ..Default::default()
                    };
                    self.capture_busy = true;
                    let host = self.host.clone();
                    self.submit(ctx, async move {
                        Event::Capture(start_broadcast(host, start).await)
                    });
                }
                watch::LocalAction::Quality(..) => {}
                watch::LocalAction::Stop(id) => {
                    self.host_action(ctx, stop_stream(self.host.clone(), id))
                }
                watch::LocalAction::RemoveViewer(stream, peer) => {
                    self.rooms.remove_viewer(stream, peer)
                }
            }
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
        self.watch.sync_local(
            ctx,
            &self.status.broadcasts,
            &self.preferences.nick,
            &self.preferences.profile,
        );
        if self.status.error != self.seen_failure {
            self.seen_failure = self.status.error.clone();
            self.show_failure = self.seen_failure.is_some();
        }
        self.watch.poll(ctx);
        if self.transmit_open
            && (self.prepared_video.is_some()
                || matches!(self.change, Some(SourceChange::Audio { .. })))
            && self.sound == AudioChoice::Application
            && !self.loading_sources
            && self.last_source_refresh.elapsed() >= Duration::from_secs(2)
        {
            self.refresh_sources(ctx);
        }
    }

    fn choose_profile_image(
        &mut self,
        ctx: &egui::Context,
        target: Option<Uuid>,
        kind: avatar::ImageKind,
    ) {
        self.avatar_loading = true;
        self.submit(ctx, async move {
            Event::ProfileImage(target, kind, avatar::choose(kind).await)
        });
    }

    fn identity(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(palette(ctx).background)
                    .corner_radius(bottom_corners(ctx)),
            )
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
                if avatar::controls(
                    ui,
                    &mut self.preferences.avatar,
                    self.avatar_loading,
                    avatar::ImageKind::Avatar,
                ) {
                    self.choose_profile_image(ctx, None, avatar::ImageKind::Avatar);
                }
                if let Some(error) = &self.avatar_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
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

    fn room_bars(&mut self, ctx: &egui::Context) {
        let colors = palette(ctx);
        let frame = egui::Frame::new()
            .fill(colors.mantle)
            .stroke(egui::Stroke::new(1.0_f32, colors.border))
            .inner_margin(egui::Margin::symmetric(12, 5));
        egui::TopBottomPanel::top("room-header")
            .frame(frame)
            .show(ctx, |ui| {
                self.rooms.header(ui, &mut self.watch);
            });
        if self.rooms.active() {
            egui::TopBottomPanel::bottom("room-profile")
                .frame(frame.corner_radius(bottom_corners(ctx)))
                .show(ctx, |ui| self.profile_bar(ui));
        }
    }

    fn profile_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let profile = &self.preferences.profile;
            let photo = avatar::show(
                ui,
                self.preferences.avatar.as_deref(),
                &mut self.avatar_texture,
                36.0,
                profile.avatar_frame,
                egui::Sense::click(),
            )
            .on_hover_text("Editar perfil");
            let name = profile_ui::nick(
                ui,
                profile,
                &self.preferences.nick,
                "",
                16.0,
                egui::Sense::click(),
            )
            .on_hover_text("Editar perfil");
            if photo.clicked() || name.clicked() {
                self.transmit_open = false;
                self.open_settings(SettingsTab::Profile);
            }
            let transmit = icon(
                ui,
                Icon::Broadcast,
                "Transmitir",
                !self.status.broadcasts.is_empty(),
            );
            self.capture_menu(ui, &transmit);
            if icon(ui, Icon::Settings, "Configurações", self.settings.is_some()).clicked() {
                self.transmit_open = false;
                if self.settings.is_some() {
                    self.close_settings(&ctx);
                } else {
                    self.open_settings(SettingsTab::General);
                }
            }
            let copied = ui.id().with("convite-copiado");
            let recent = ui
                .data(|data| data.get_temp::<Instant>(copied))
                .is_some_and(|time| time.elapsed() < Duration::from_secs(2));
            let label = if recent {
                "Convite copiado"
            } else {
                "Copiar convite"
            };
            let invite = style::control_icon(ui, Icon::Send, label, recent);
            if invite.hovered() {
                egui::Area::new(invite.id.with("invite-tooltip"))
                    .order(egui::Order::Tooltip)
                    .pivot(egui::Align2::CENTER_BOTTOM)
                    .fixed_pos(invite.rect.center_top() - Vec2::new(0.0, 5.0))
                    .interactable(false)
                    .show(&ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(label);
                        });
                    });
            }
            if invite.clicked() && self.rooms.copy_invite(&ctx) {
                ui.data_mut(|data| data.insert_temp(copied, Instant::now()));
            }
        });
    }

    fn open_settings(&mut self, tab: SettingsTab) {
        self.settings
            .get_or_insert_with(|| Settings {
                id: Uuid::new_v4(),
                preferences: self.preferences.clone(),
                tab,
                log_input: self
                    .preferences
                    .log_directory
                    .as_ref()
                    .map_or_else(String::new, |path| path.to_string_lossy().into_owned()),
                error: None,
            })
            .tab = tab;
    }

    fn capture_menu(&mut self, ui: &mut egui::Ui, button: &egui::Response) {
        popup(ui, button, true, |ui| {
            ui.set_width(210.0);
            let ctx = ui.ctx().clone();
            let busy = self.capture_busy || self.status.starting;
            for &kind in display::Kind::available(self.camera_available) {
                let label = egui::Button::new(kind.action()).min_size(Vec2::new(210.0, 25.0));
                if ui.add_enabled(!busy, label).clicked() {
                    ui.memory_mut(|memory| memory.close_popup());
                    self.open_capture(&ctx, kind, None);
                }
            }
            if busy && self.status.starting && ui.button("Cancelar captura").clicked() {
                ui.memory_mut(|memory| memory.close_popup());
                self.runtime.spawn(cancel_capture(self.host.clone()));
            }
            let hidden = self
                .status
                .broadcasts
                .iter()
                .filter(|status| !status.preview.enabled());
            if hidden.clone().next().is_some() {
                ui.separator();
            }
            for status in hidden {
                ui.horizontal(|ui| {
                    ui.add_sized([135.0, 28.0], egui::Label::new(&status.title).truncate())
                        .on_hover_text(&status.title);
                    if icon(ui, Icon::Restore, "Restaurar prévia", false).clicked() {
                        status.preview.set_enabled(true);
                        ui.memory_mut(|memory| memory.close_popup());
                    }
                    ui.add_enabled_ui(!self.host_busy, |ui| {
                        if icon(ui, Icon::StopBroadcast, "Encerrar transmissão", false).clicked() {
                            self.watch
                                .queue_local_action(watch::LocalAction::Stop(status.id));
                            ui.memory_mut(|memory| memory.close_popup());
                        }
                    });
                });
            }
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
        let mut prepare_report = false;
        let mut choose_image = None;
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
                    ] { ui.selectable_value(&mut settings.tab, tab, label); }
                });
                ui.separator();
                match settings.tab {
                    SettingsTab::General => {
                        ui.checkbox(&mut settings.preferences.auto_watch, "Entrar automaticamente nas transmissões da sala");
                        ui.checkbox(&mut settings.preferences.room_sounds, "Sons de entrada e saída");
                        ui.separator();
                        ui.label(RichText::new("Rede · TURN opcional").strong());
                        ui.add(egui::TextEdit::singleline(settings.preferences.turn.get_or_insert_with(String::new))
                            .password(true).hint_text("turns://usuario:senha@servidor:5349")
                            .char_limit(2048).desired_width(f32::INFINITY));
                        ui.separator();
                        ui.label(RichText::new("Pasta de logs").strong());
                        if let Some(path) = self.host.log.directory() {
                            ui.label(path.to_string_lossy());
                            ui.horizontal_wrapped(|ui| {
                                if ui.small_button("Abrir pasta de logs").clicked() {
                                    settings.error = open_path(&path).err().map(|error| format!("Falha ao abrir a pasta de logs · {error}"));
                                }
                                if ui.small_button("Copiar caminho").clicked() {
                                    ctx.copy_text(path.to_string_lossy().into_owned());
                                }
                            });
                        } else {
                            ui.colored_label(ui.visuals().error_fg_color, "Gravação em arquivo indisponível.");
                        }
                        ui.add(egui::TextEdit::singleline(&mut settings.log_input)
                            .hint_text("Pasta padrão").desired_width(f32::INFINITY));
                        if ui.small_button("Usar pasta padrão").clicked() { settings.log_input.clear(); }
                        ui.separator();
                        prepare_report = ui.add_enabled(!self.preparing_report, egui::Button::new("Preparar relatório")).clicked();
                        if self.preparing_report { ui.spinner(); }
                    }
                    SettingsTab::Profile => {
                        ui.label(RichText::new("Nick").strong());
                        ui.add(egui::TextEdit::singleline(&mut settings.preferences.nick)
                            .char_limit(24).desired_width(280.0));
                        let profile = &mut settings.preferences.profile;
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Fonte do nick");
                            egui::ComboBox::from_id_salt("nick-font").selected_text(profile.font.label()).show_ui(ui, |ui| {
                                for &font in NickFont::ALL { ui.selectable_value(&mut profile.font, font, font.label()); }
                            });
                            ui.label("Efeito");
                            egui::ComboBox::from_id_salt("nick-effect").selected_text(profile.effect.label()).show_ui(ui, |ui| {
                                for &effect in NickEffect::ALL { ui.selectable_value(&mut profile.effect, effect, effect.label()); }
                            });
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Moldura");
                            egui::ComboBox::from_id_salt("avatar-frame").selected_text(profile.avatar_frame.label()).show_ui(ui, |ui| {
                                for &frame in AvatarFrame::ALL { ui.selectable_value(&mut profile.avatar_frame, frame, frame.label()); }
                            });
                            ui.label("Placa de identificação");
                            egui::ComboBox::from_id_salt("nameplate").selected_text(profile.nameplate.label()).show_ui(ui, |ui| {
                                for &nameplate in Nameplate::ALL { ui.selectable_value(&mut profile.nameplate, nameplate, nameplate.label()); }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label("Cor do nick");
                            let default = palette(ctx).text.to_array();
                            if let Some(color) = &mut settings.preferences.profile.color {
                                ui.color_edit_button_srgb(color);
                                if ui.small_button("Usar tema").clicked() { settings.preferences.profile.color = None; }
                            } else if ui.small_button("Escolher cor").clicked() {
                                settings.preferences.profile.color = Some([default[0], default[1], default[2]]);
                            }
                            profile_ui::nick(ui, &settings.preferences.profile, &settings.preferences.nick, "", 16.0, egui::Sense::hover());
                        });
                        ui.label("Bio");
                        ui.add(egui::TextEdit::multiline(&mut settings.preferences.profile.bio)
                            .char_limit(BIO_LIMIT).desired_width(f32::INFINITY).desired_rows(3));
                        ui.separator();
                        ui.weak("Sua foto, seu banner e sua bio aparecem para quem estiver na sala.");
                        if avatar::controls(ui, &mut settings.preferences.avatar, self.avatar_loading, avatar::ImageKind::Avatar) {
                            choose_image = Some(avatar::ImageKind::Avatar);
                        }
                        if avatar::controls(ui, &mut settings.preferences.banner, self.avatar_loading, avatar::ImageKind::Banner) {
                            choose_image = Some(avatar::ImageKind::Banner);
                        }
                        ui.collapsing("Badge de criador", |ui| {
                            let code = settings.preferences.creator_code.get_or_insert_with(String::new);
                            ui.add(egui::TextEdit::singleline(code).password(true)
                                .hint_text("Código privado de ativação").char_limit(64).desired_width(280.0));
                        });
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
                            "Automático tenta H.264 por AMD AMF ou Media Foundation e usa VP8 se necessário."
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
                }
                ui.separator();
                if ui.add(primary_button(ui, "Salvar")).clicked() {
                    let Some(nick) = signal::nickname(&settings.preferences.nick) else {
                        settings.error = Some("Informe um nick para salvar o perfil.".into());
                        return;
                    };
                    settings.preferences.nick = nick;
                    settings.preferences.profile.normalize();
                    if let Some(code) = &mut settings.preferences.creator_code {
                        *code = code.trim().to_owned();
                        if code.is_empty() {
                            settings.preferences.creator_code = None;
                        } else if crate::profile::creator_secret(code).is_none() {
                            settings.error = Some("Código de ativação do criador inválido.".into());
                            return;
                        }
                    }
                    if let Some(turn) = &mut settings.preferences.turn {
                        *turn = turn.trim().to_owned();
                        if turn.is_empty() {
                            settings.preferences.turn = None;
                        } else if !crate::preferences::valid_turn(turn) {
                            settings.error = Some("Use um endereço TURN válido que comece com turn:// ou turns://.".into());
                            return;
                        }
                    }
                    settings.preferences.log_directory = (!settings.log_input.trim().is_empty())
                        .then(|| PathBuf::from(settings.log_input.trim()));
                    let change = if self.preferences.log_directory != settings.preferences.log_directory
                        || self.host.log.directory().is_none() {
                        self.host.log.change_directory(settings.preferences.log_directory.as_deref())
                    } else { Ok(()) };
                    match change {
                        Ok(()) => {
                            self.preferences = settings.preferences.clone();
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
        if let Some(kind) = choose_image {
            let id = settings.id;
            self.choose_profile_image(ctx, Some(id), kind);
            return;
        }
        if prepare_report {
            self.preparing_report = true;
            let log = self.host.log.clone();
            self.submit(ctx, async move {
                Event::Report(
                    tokio::task::spawn_blocking(move || log.prepare_report())
                        .await
                        .map_err(Into::into)
                        .and_then(|result| result.map_err(Into::into)),
                )
            });
        }
        if saved || !open {
            self.close_settings(ctx);
        }
    }
    fn report_window(&mut self, ctx: &egui::Context) {
        let Some(path) = self.report.clone() else {
            return;
        };
        let mut open = true;
        egui::Window::new("Relatório de diagnóstico")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_width(470.0);
                ui.label("Revise o relatório. Os dados técnicos serão formatados e incluídos na própria issue.");
                ui.weak(path.to_string_lossy());
                ui.separator();
                ui.label(RichText::new("O que aconteceu?").strong());
                ui.add(
                    egui::TextEdit::multiline(&mut self.report_message)
                        .hint_text("Descreva o erro, o que você estava fazendo e o que esperava que acontecesse.")
                        .char_limit(1_600)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY),
                );
                if crate::report::configured() {
                    ui.weak("O envio direto não exige uma conta do GitHub. Nenhuma credencial do GitHub fica no aplicativo.");
                } else {
                    ui.weak("O envio direto não foi configurado nesta versão. O formulário compacto do GitHub exige uma conta.");
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Abrir relatório").clicked() {
                        if let Err(error) = open_path(&path) {
                            self.host.log.warn("relatório", format_args!("Falha ao abrir o arquivo · {error}"));
                            self.report_error = Some(format!("Falha ao abrir o relatório · {error}"));
                        }
                    }
                    if ui.button("Copiar caminho").clicked() {
                        ctx.copy_text(path.to_string_lossy().into_owned());
                    }
                    let described = !self.report_message.trim().is_empty();
                    let direct = crate::report::configured();
                    let enabled = described && !self.submitting_report;
                    let label = if self.submitting_report {
                        "Enviando…"
                    } else if direct {
                        "Enviar relatório"
                    } else {
                        "Abrir formulário no GitHub"
                    };
                    if ui.add_enabled(enabled, primary_button(ui, label))
                        .on_disabled_hover_text("Escreva uma mensagem sobre o erro primeiro.")
                        .clicked() {
                        if direct {
                            let message = self.report_message.clone();
                            let path = path.clone();
                            self.submitting_report = true;
                            self.report_error = None;
                            self.created_issue = None;
                            self.submit(ctx, async move {
                                Event::ReportSubmitted(
                                    tokio::task::spawn_blocking(move || submit_report(&message, &path))
                                        .await
                                        .map_err(Into::into)
                                        .and_then(|result| result),
                                )
                            });
                        } else {
                            match report_issue_url(&self.report_message, &path)
                                .and_then(|url| open_url(&url)) {
                                Ok(()) => {
                                    self.report_error = None;
                                    self.host.log.info(
                                        "relatório",
                                        format_args!(
                                            "Formulário compacto aberto · arquivo={} · descrição={} caracteres",
                                            path.file_name().unwrap_or_default().to_string_lossy(),
                                            self.report_message.chars().count(),
                                        ),
                                    );
                                }
                                Err(error) => {
                                    let message = format!("Falha ao abrir o GitHub · {error}");
                                    self.host.log.warn("relatório", &message);
                                    self.report_error = Some(message);
                                }
                            }
                        }
                    }
                    if let Some(issue) = &self.created_issue
                        && ui.button("Abrir issue criada").clicked()
                        && let Err(error) = open_url(issue)
                    {
                        self.report_error = Some(format!("Falha ao abrir a issue · {error}"));
                    }
                });
                if let Some(error) = &self.report_error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                } else if self.created_issue.is_some() {
                    ui.colored_label(palette(ctx).accent, "Relatório enviado e issue criada. Obrigado!");
                } else if !self.report_message.is_empty() {
                    ui.weak(if crate::report::configured() {
                        "A descrição, a tabela do ambiente e os eventos recentes serão enviados para a API de relatos."
                    } else {
                        "O GitHub abrirá com uma versão compacta da descrição e da tabela técnica."
                    });
                }
            });
        if !open {
            self.report = None;
            self.report_message.clear();
            self.report_error = None;
            self.created_issue = None;
            self.submitting_report = false;
        }
    }
}

impl eframe::App for Desktop {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, if cfg!(windows) { 1.0 } else { 0.0 }]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.activity.save(&self.host.log);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(any(windows, target_os = "linux"))]
        self.window_corners.update(
            _frame,
            ctx,
            if self.watch.fullscreen() {
                0
            } else {
                window::corners(ctx)
            },
        );
        self.events(ctx);
        if !self.watch.fullscreen() {
            self.title_bar(ctx);
        }
        if self.preferences.nick.is_empty() {
            self.identity(ctx);
            return;
        }
        if let Some(link) = self.startup_invite.take() {
            self.rooms.open_invite(ctx, &self.preferences.nick, link);
        }
        self.poll(ctx);
        self.watch.update(ctx);
        let badges = self.activity.tick(
            self.rooms.active() && !self.status.broadcasts.is_empty(),
            self.watch.receiving_video(),
            &self.host.log,
        );
        self.rooms.sync(
            ctx,
            &self.status,
            &mut self.watch,
            &self.preferences,
            badges,
        );
        if !self.rooms.active() {
            self.transmit_open = false;
        }
        if !self.transmit_open {
            self.prepared_video = None;
        }
        if !self.watch.fullscreen() {
            if self.rooms.active() {
                self.room_bars(ctx);
            }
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
                    .corner_radius(if self.rooms.active() {
                        egui::CornerRadius::ZERO
                    } else {
                        bottom_corners(ctx)
                    })
                    .inner_margin(margin),
            )
            .show(ctx, |ui| {
                if self.rooms.active() {
                    if let Some(button) = self.watch.show(ui) {
                        self.capture_menu(ui, &button);
                    }
                } else {
                    self.rooms.menu(ui, &self.preferences.nick);
                }
            });
        self.watch.show_pip(ctx);
        if !self.watch.fullscreen() {
            self.rooms.mini_profile(ctx);
        }
        self.local_actions(ctx);
        if self.transmit_open {
            self.transmit_window(ctx);
        }
        self.settings_window(ctx);
        self.report_window(ctx);
        ctx.request_repaint_after(Duration::from_millis(300));
    }
}

fn bottom_corners(ctx: &egui::Context) -> egui::CornerRadius {
    let radius = window::corners(ctx);
    egui::CornerRadius {
        nw: 0,
        ne: 0,
        sw: radius,
        se: radius,
    }
}

fn open_path(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = Command::new("explorer.exe");
    #[cfg(not(windows))]
    let mut command = Command::new("xdg-open");
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
    }
    let mut child = command.arg(path).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn open_url(url: &str) -> std::io::Result<()> {
    #[cfg(windows)]
    let mut command = Command::new("explorer.exe");
    #[cfg(not(windows))]
    let mut command = Command::new("xdg-open");
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        command.env_remove("LD_LIBRARY_PATH");
        command.env_remove("LD_PRELOAD");
        command.env_remove("GST_PLUGIN_PATH");
        command.env_remove("GST_PLUGIN_SYSTEM_PATH");
    }
    let mut child = command.arg(url).spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn report_issue_url(message: &str, report: &Path) -> std::io::Result<String> {
    let report_content = fs::read_to_string(report)?;
    let filename = report.file_name().unwrap_or_default().to_string_lossy();
    let title = percent_encode(&report_title());
    // GitHub and intermediary proxies commonly reject request targets around
    // 8 KiB. Keep this fallback below that boundary. The direct API transports
    // the complete report in a POST body and is not subject to this limit.
    for (message_limit, log_limit) in [(1_600, 1_200), (1_000, 400), (600, 0), (300, 0)] {
        let message = truncate_text(message.trim(), message_limit);
        let body = report_issue_body(&message, &filename, &report_content, log_limit);
        let url = format!(
            "https://github.com/SmileZ115/nexo-p2p/issues/new?title={title}&body={}",
            percent_encode(&body),
        );
        if url.len() <= 7_000 {
            return Ok(url);
        }
    }
    Err(std::io::Error::other(
        "O relatório é grande demais para abrir no navegador.",
    ))
}

fn report_title() -> String {
    format!("Relatório do Janjinha {}", env!("CARGO_PKG_VERSION"))
}

fn submit_report(message: &str, report_path: &Path) -> Result<crate::report::Submitted> {
    let report = fs::read_to_string(report_path).context("Falha ao ler o relatório local")?;
    let filename = report_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let body = report_issue_body(message, &filename, &report, 48_000);
    if body.len() > 60 * 1024 {
        return Err(anyhow!(
            "O relatório ultrapassou o limite seguro de 60 KiB."
        ));
    }
    crate::report::submit(&report_title(), &body)
}

fn report_issue_body(message: &str, filename: &str, report: &str, log_limit: usize) -> String {
    let mut rows = Vec::<(String, String)>::new();
    if let Some(title) = report.lines().find(|line| !line.trim().is_empty()) {
        rows.push(("Relatório".into(), title.trim().into()));
    }
    for line in report.lines().take(32) {
        let Some((event, detail)) = diagnostic_entry(line) else {
            continue;
        };
        let label = match event {
            "app" => "Aplicativo".to_owned(),
            "sistema" => "Sistema".to_owned(),
            "sessão" => "Sessão gráfica".to_owned(),
            "hardware" => "Hardware".to_owned(),
            "ambiente" => "Mídia".to_owned(),
            "plugins" => {
                let group = detail.split(" · ").next().unwrap_or("Componentes");
                format!("Plugins — {group}")
            }
            "áudio" => "Áudio".to_owned(),
            "interface" => "Interface".to_owned(),
            _ => continue,
        };
        if rows
            .iter()
            .any(|(current, value)| current == &label && value == detail)
        {
            continue;
        }
        rows.push((label, truncate_text(detail, 480)));
        if rows.len() >= 15 {
            break;
        }
    }
    let mut body = format!(
        "## O que aconteceu\n\n{}\n\n## Dados técnicos\n\n| Área | Dados |\n| --- | --- |\n",
        message.trim()
    );
    for (area, detail) in rows {
        body.push_str(&format!(
            "| {} | {} |\n",
            table_cell(&area),
            table_cell(&detail)
        ));
    }
    body.push_str(&format!("\nArquivo local: `{}`\n", table_cell(filename)));
    if log_limit > 0 {
        let recent = recent_diagnostics(report, log_limit);
        if !recent.is_empty() {
            body.push_str(
                "\n<details>\n<summary>Eventos recentes do relatório</summary>\n\n```text\n",
            );
            body.push_str(&recent.replace("```", "'''"));
            body.push_str("\n```\n</details>\n");
        }
    }
    body
}

fn diagnostic_entry(line: &str) -> Option<(&str, &str)> {
    let open = line.find('[')?;
    let close = line[open + 1..].find(']')? + open + 1;
    let event = &line[open + 1..close];
    let detail = line[close + 1..].trim();
    (!event.is_empty() && !detail.is_empty()).then_some((event, detail))
}

fn recent_diagnostics(report: &str, limit: usize) -> String {
    let mut lines = Vec::new();
    let mut used = 0;
    for line in report.lines().rev() {
        if diagnostic_entry(line).is_none() {
            continue;
        }
        let line = truncate_text(line, 420);
        let required = line.len() + usize::from(!lines.is_empty());
        if used + required > limit {
            break;
        }
        used += required;
        lines.push(line);
    }
    lines.reverse();
    lines.join("\n")
}

fn table_cell(value: &str) -> String {
    value
        .replace('|', "\\|")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned()
}

fn truncate_text(value: &str, limit: usize) -> String {
    let mut text: String = value.chars().take(limit).collect();
    if value.chars().count() > limit {
        text.push('…');
    }
    text
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn load_source_icon(ctx: &egui::Context, source: &audio::App) -> Option<egui::TextureHandle> {
    let path = source.icon.as_ref()?;
    #[cfg(target_os = "linux")]
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
    {
        use resvg::{tiny_skia, usvg};
        let options = usvg::Options {
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                ..Default::default()
            },
            ..Default::default()
        };
        let data = fs::read(path).ok()?;
        let tree = usvg::Tree::from_data(&data, &options).ok()?;
        let scale = 64.0 / tree.size().width().max(tree.size().height());
        let width = (tree.size().width() * scale).round().clamp(1.0, 64.0) as u32;
        let height = (tree.size().height() * scale).round().clamp(1.0, 64.0) as u32;
        let mut pixmap = tiny_skia::Pixmap::new(width, height)?;
        resvg::render(
            &tree,
            tiny_skia::Transform::from_scale(scale, scale),
            &mut pixmap.as_mut(),
        );
        let image = egui::ColorImage::from_rgba_premultiplied(
            [width as usize, height as usize],
            pixmap.data(),
        );
        return Some(ctx.load_texture(
            format!("audio-app:{}", path.display()),
            image,
            egui::TextureOptions::LINEAR,
        ));
    }
    let image = image::open(path).ok()?.thumbnail(64, 64).into_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let pixels = image.into_raw();
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &pixels);
    Some(ctx.load_texture(
        format!("audio-app:{}:{}", source.label, path.display()),
        image,
        egui::TextureOptions::LINEAR,
    ))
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
        format!(
            "Vídeo enviado · {} × {} · {}/{} fps · {}",
            status.preset.width,
            status.preset.height,
            status
                .metrics
                .map_or_else(|| "—".into(), |sample| sample.encoded_fps.to_string()),
            status.preset.fps,
            status.audio_source,
        ),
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

#[cfg(test)]
mod report_tests {
    use super::{percent_encode, report_issue_body, report_issue_url};

    #[test]
    fn technical_report_becomes_a_markdown_table_and_recent_log() {
        let report = "Relatório do Janjinha 0.10.0\n\
2026-11-20T14:17:06.573Z INFO [sistema] SO=linux · arquitetura=x86_64\n\
2026-11-20T14:17:06.573Z INFO [sessão] Tipo=Wayland · compositor=KDE\n\
2026-11-20T14:17:06.573Z INFO [hardware] CPU=Ryzen 5 5600 · GPU=RX 6600\n\
2026-11-20T14:17:06.573Z INFO [plugins] Captura · pipewiresrc=1.4.2\n\
2026-11-20T14:18:00.000Z AVISO [webrtc] estado=failed\n";
        let body = report_issue_body("A tela ficou preta.", "relatorio.txt", report, 2_000);
        assert!(body.contains("| Sistema | SO=linux · arquitetura=x86_64 |"));
        assert!(body.contains("| Sessão gráfica | Tipo=Wayland · compositor=KDE |"));
        assert!(body.contains("| Hardware | CPU=Ryzen 5 5600 · GPU=RX 6600 |"));
        assert!(body.contains("| Plugins — Captura | Captura · pipewiresrc=1.4.2 |"));
        assert!(body.contains("<summary>Eventos recentes do relatório</summary>"));
        assert!(body.contains("AVISO [webrtc] estado=failed"));
        assert!(percent_encode(&body).contains("%7C%20Sistema%20%7C"));
    }

    #[test]
    fn browser_fallback_stays_below_common_request_target_limit() {
        let report = "Relatório do Janjinha 0.11.0\n\
2026-11-20T14:17:06.573Z INFO [sistema] SO=linux · arquitetura=x86_64 · threads=12\n\
2026-11-20T14:17:06.573Z INFO [sessão] Tipo=Wayland · desktop=KDE · compositor=kwin_wayland\n\
2026-11-20T14:17:06.573Z INFO [hardware] CPU=Ryzen 5 5600 · GPU=RX 6600 · RAM=16 GiB\n\
2026-11-20T14:17:06.573Z INFO [plugins] Captura · pipewiresrc=1.6.9 · ximagesrc=1.22.0\n";
        let path =
            std::env::temp_dir().join(format!("janjinha-report-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&path, report).unwrap();
        let url = report_issue_url(&"descrição longa ".repeat(140), &path).unwrap();
        let _ = std::fs::remove_file(path);
        assert!(
            url.len() <= 7_000,
            "URL do fallback tem {} bytes",
            url.len()
        );
        assert!(url.contains("issues/new?title="));
    }
}
