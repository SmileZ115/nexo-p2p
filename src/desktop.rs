mod activity;
mod avatar;
mod cues;
mod economy;
mod emotes;
mod friends;
mod icons;
mod identity_art;
mod profile_decor;
mod profile_editor;
mod profile_motion;
mod profile_ui;
mod report_ui;
mod rooms;
mod settings_ui;
mod style;
mod watch;
mod window;

use std::{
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
    preferences::Preferences,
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
    FriendsReady(Result<iroh::Endpoint>),
    AccountRegistered(Result<(iroh::EndpointId, String)>),
    ContactFound(Result<crate::direct::Contact>),
    FriendMessageSent(iroh::EndpointId, Uuid, String, Result<()>),
    FriendFilePicked(Option<Uuid>, iroh::EndpointId, Result<Option<PathBuf>>),
    FriendDownloadDirPicked(Option<Uuid>, iroh::EndpointId, Uuid, Result<Option<PathBuf>>),
    FriendFileSent(Option<Uuid>, iroh::EndpointId, Uuid, Result<()>),
    UpdateChecked(Result<Option<crate::updater::UpdateInfo>>),
    UpdateInstalled(Result<()>),
}

struct Desktop {
    host: Arc<Host>,
    runtime: Handle,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    transmit_open: bool,
    settings: Option<Settings>,
    report: Option<report_ui::Draft>,
    preparing_report: bool,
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
    wallet: economy::Wallet,
    shop: economy::Shop,
    release: crate::preferences::ReleaseState,
    friends: friends::Friends,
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
    exit_prompt: Option<ExitPrompt>,
    closing: bool,
    about_open: bool,
    update: UpdateState,
}

enum UpdateAction {
    Install(crate::updater::UpdateInfo),
    OpenPage(String),
    Dismiss,
}

enum UpdateState {
    Idle,
    Available(crate::updater::UpdateInfo),
    Downloading {
        info: crate::updater::UpdateInfo,
        progress: Arc<crate::updater::DownloadProgress>,
    },
    Error {
        info: crate::updater::UpdateInfo,
        message: String,
    },
    Dismissed,
}

#[derive(Clone, Copy)]
enum ExitPrompt {
    App,
    Room,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
enum SettingsTab {
    #[default]
    General,
    Profile(profile_editor::Tab),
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
    profile_editor: profile_editor::Editor,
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
            let mut app = Desktop {
                host,
                runtime,
                tx,
                rx,
                transmit_open: false,
                settings: None,
                report: None,
                preparing_report: false,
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
                wallet: economy::Wallet::load(),
                shop: economy::Shop::default(),
                release: crate::preferences::ReleaseState::activate(),
                friends: friends::Friends::load(),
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
                exit_prompt: None,
                closing: false,
                about_open: false,
                update: UpdateState::Idle,
            };
            if !app.preferences.nick.is_empty() && app.friends.should_listen() {
                app.start_friends(&cc.egui_ctx);
            }
            app.test_performance(&cc.egui_ctx);
            app.monitor_cameras(&cc.egui_ctx);
            app.check_updates(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
    .map_err(|error| anyhow!("Falha ao abrir a janela do Janjinha: {error}"))
}

impl Desktop {
    fn window_header(&mut self, ctx: &egui::Context) {
        let p = palette(ctx);
        let radius = window::corners(ctx);
        egui::TopBottomPanel::top("janjinha-window-header")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.mantle)
                    .corner_radius(egui::CornerRadius {
                        nw: radius,
                        ne: radius,
                        sw: 0,
                        se: 0,
                    })
                    .inner_margin(egui::Margin::symmetric(10, 3)),
            )
            .show(ctx, |ui| {
                self.title_controls(ui);
                if self.rooms.active() {
                    ui.separator();
                    let participants_available = self.settings.is_none()
                        && self.report.is_none()
                        && !self.shop.open
                        && !self.friends.blocks_participants()
                        && !self.transmit_open
                        && self.release.saw_news
                        && self.exit_prompt.is_none();
                    if self.rooms.header(ui, participants_available) {
                        self.exit_prompt = Some(ExitPrompt::Room);
                    }
                    self.rooms.header_notice(ui);
                }
            });
    }

    fn title_controls(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let p = palette(&ctx);
        let (bar, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::hover());
        use crate::preferences::WindowButtons;
        let style = self
            .settings
            .as_ref()
            .map_or(self.preferences.window_buttons, |settings| {
                settings.preferences.window_buttons
            });
        let mut drag = bar;
        if style == WindowButtons::Mac {
            drag.min.x += 102.0;
        } else {
            drag.max.x -= 144.0;
        }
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
        let layout = if style == WindowButtons::Mac {
            Layout::left_to_right(Align::Center)
        } else {
            Layout::right_to_left(Align::Center)
        };
        let mut controls = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("title-controls")
                .max_rect(bar)
                .layout(layout),
        );
        let (maximize_icon, maximize_label) = if maximized {
            (Icon::WindowRestore, "Restaurar janela")
        } else {
            (Icon::WindowMaximize, "Maximizar janela")
        };
        let close = (
            Icon::Close,
            "Fechar janela",
            egui::Color32::from_rgb(255, 95, 87),
        );
        let minimize = (
            Icon::Minimize,
            "Minimizar janela",
            egui::Color32::from_rgb(254, 188, 46),
        );
        let maximize = (
            maximize_icon,
            maximize_label,
            egui::Color32::from_rgb(40, 200, 64),
        );
        let buttons = if style == WindowButtons::Mac {
            [close, minimize, maximize]
        } else {
            [close, maximize, minimize]
        };
        for (glyph, label, color) in buttons {
            if !window::control(&mut controls, style, glyph, label, color).clicked() {
                continue;
            }
            match glyph {
                Icon::Close => self.exit_prompt = Some(ExitPrompt::App),
                Icon::Minimize => ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                _ => ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized)),
            }
        }
    }

    fn footer_actions(&mut self, ui: &mut egui::Ui) {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            self.friend_actions(ui);
            self.shop_actions(ui);
            if self.rooms.active() {
                self.room_files_button(ui);
            }
        });
    }

    fn home_footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("home-footer")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(palette(ctx).mantle)
                    .corner_radius(bottom_corners(ctx))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if icon(ui, Icon::Settings, "Configurações", self.settings.is_some()).clicked()
                    {
                        self.open_settings(SettingsTab::General);
                    }
                    if info_icon_button(ui, self.about_open).clicked() {
                        self.about_open = !self.about_open;
                    }
                    self.footer_actions(ui);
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
                    let kind_label = match kind {
                        avatar::ImageKind::Avatar => "avatar",
                        avatar::ImageKind::Banner => "banner",
                    };
                    let log = self.host.log.clone();
                    let update =
                        |photo: &mut Option<Vec<u8>>, error: &mut Option<String>| match result {
                            Ok(Some(new_photo)) => {
                                log.info(
                                    "perfil",
                                    format_args!(
                                        "Imagem carregada ({kind_label}, {} bytes)",
                                        new_photo.len()
                                    ),
                                );
                                *photo = Some(new_photo);
                                *error = None;
                            }
                            Ok(None) => {}
                            Err(failure) => {
                                log.warn(
                                    "perfil",
                                    format_args!("Falha ao processar {kind_label}: {failure:#}"),
                                );
                                eprintln!("[perfil] falha ao processar {kind_label}: {failure:#}");
                                *error = Some(failure.to_string());
                            }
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
                            if settings.error.is_none() {
                                match kind {
                                    avatar::ImageKind::Avatar => {
                                        self.preferences
                                            .avatar
                                            .clone_from(&settings.preferences.avatar);
                                    }
                                    avatar::ImageKind::Banner => {
                                        self.preferences
                                            .banner
                                            .clone_from(&settings.preferences.banner);
                                    }
                                }
                                if let Err(error) = self.preferences.save() {
                                    self.host.log.warn(
                                        "perfil",
                                        format_args!(
                                            "Falha ao salvar {kind_label} no disco: {error}"
                                        ),
                                    );
                                    settings.error =
                                        Some(format!("Falha ao salvar no disco · {error}"));
                                }
                            }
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
                            #[cfg(target_os = "linux")]
                            let sources = {
                                let mut sources = sources;
                                for (app, selected) in
                                    self.sources.iter().zip(&self.selected_sources)
                                {
                                    if *selected
                                        && !sources.iter().any(|source| source.key == app.key)
                                    {
                                        sources.push(app.clone());
                                    }
                                }
                                sources
                            };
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
                            self.activity.diagnostic(false, &self.host.log);
                            self.report = Some(report_ui::Draft::new(path));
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
                Event::ReportSubmitted(result) => self.finish_diagnostic(result),
                Event::FriendsReady(result) => self.finish_friends(ctx, result),
                Event::AccountRegistered(result) => self.finish_account(result),
                Event::ContactFound(result) => self.finish_contact_lookup(result),
                Event::FriendMessageSent(peer, id, text, result) => {
                    self.finish_dm(peer, id, text, result)
                }
                Event::FriendFilePicked(room, peer, result) => {
                    self.friend_file_picked(ctx, room, peer, result)
                }
                Event::FriendDownloadDirPicked(room, peer, id, result) => {
                    self.friend_download_dir_picked(room, peer, id, result)
                }
                Event::FriendFileSent(room, peer, id, result) => {
                    self.friends.finish_file(
                        room,
                        peer,
                        id,
                        result.map(|()| "Arquivo entregue e verificado.".into()),
                    );
                }
                Event::UpdateChecked(result) => match result {
                    Ok(Some(info)) => {
                        self.host.log.info(
                            "atualização",
                            format_args!("Nova versão disponível: v{}", info.version),
                        );
                        if matches!(self.update, UpdateState::Idle) {
                            self.update = UpdateState::Available(info);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.host.log.info(
                            "atualização",
                            format_args!("Verificação de atualização ignorada · {error:#}"),
                        );
                    }
                },
                Event::UpdateInstalled(result) => match result {
                    Ok(()) => {
                        self.host.log.info(
                            "atualização",
                            "Atualização pronta; reiniciando o Janjinha",
                        );
                        self.closing = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        self.host.log.warn(
                            "atualização",
                            format_args!("Falha ao aplicar atualização · {message}"),
                        );
                        if let UpdateState::Downloading { info, .. } =
                            std::mem::replace(&mut self.update, UpdateState::Idle)
                        {
                            self.update = UpdateState::Error { info, message };
                        }
                    }
                },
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
            _ => Some(audio::Source::System {
                exclude_discord: self.preferences.ignore_discord_audio,
            }),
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
                opus: Some(self.preferences.opus),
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
                ui.label(format!(
                    "Seus amigos verão este nome na transmissão. Até {} caracteres.",
                    signal::NICK_LIMIT
                ));
                let input = ui.add(
                    egui::TextEdit::singleline(&mut self.nick_input)
                        .hint_text("Escolha um nick")
                        .char_limit(96)
                        .desired_width(320.0),
                );
                if input.changed() {
                    use unicode_segmentation::UnicodeSegmentation;
                    self.nick_input = self
                        .nick_input
                        .graphemes(true)
                        .take(signal::NICK_LIMIT)
                        .collect();
                }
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
                        self.preferences.record_profile_date();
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

    fn room_footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("room-profile")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .stroke(egui::Stroke::new(1.0_f32, palette(ctx).border))
                    .fill(palette(ctx).mantle)
                    .corner_radius(bottom_corners(ctx))
                    .inner_margin(egui::Margin::symmetric(12, 4)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    self.profile_bar(ui);
                    self.footer_actions(ui);
                });
            });
    }

    fn confirm_exit(&mut self, ctx: &egui::Context) {
        let Some(action) = self.exit_prompt else {
            return;
        };
        let (question, action_label) = match action {
            ExitPrompt::App => ("Tem certeza de que deseja fechar o Janjinha?", "Fechar"),
            ExitPrompt::Room => ("Tem certeza de que deseja sair da sala?", "Sair da sala"),
        };
        let response = egui::Modal::new(egui::Id::new("confirm-exit")).show(ctx, |ui| {
            ui.set_min_width(305.0);
            ui.heading(action_label);
            ui.label(question);
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                (
                    ui.button("Cancelar").clicked(),
                    ui.add(primary_button(ui, action_label)).clicked(),
                )
            })
            .inner
        });
        if response.inner.1 {
            self.exit_prompt = None;
            match action {
                ExitPrompt::App => {
                    self.closing = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                ExitPrompt::Room => self.rooms.close_room(ctx, &mut self.watch),
            }
        } else if response.inner.0 || response.should_close() {
            self.exit_prompt = None;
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
                38.0,
                profile.avatar_frame,
                egui::Sense::click(),
            );
            let max_label_width = (ui.available_width() - 112.0).clamp(100.0, 236.0);
            let name = if profile.status.is_empty() {
                ui.scope(|ui| {
                    ui.set_max_width(max_label_width);
                    profile_ui::nick(
                        ui,
                        profile,
                        &self.preferences.nick,
                        "",
                        16.0,
                        egui::Sense::click(),
                    )
                })
                .inner
            } else {
                ui.vertical(|ui| {
                    ui.set_max_width(max_label_width);
                    ui.add_space(2.0);
                    ui.spacing_mut().item_spacing.y = 1.0;
                    let name = profile_ui::nick(
                        ui,
                        profile,
                        &self.preferences.nick,
                        "",
                        16.0,
                        egui::Sense::click(),
                    );
                    ui.add(
                        egui::Label::new(RichText::new(&profile.status).size(11.0).weak())
                            .truncate()
                            .selectable(false),
                    );
                    name
                })
                .inner
            };
            if photo.on_hover_text("Editar perfil").clicked()
                || name.on_hover_text("Editar perfil").clicked()
            {
                self.transmit_open = false;
                self.open_settings(SettingsTab::Profile(profile_editor::Tab::Identity));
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
            } else if self.host.options.lan {
                "Copiar convite"
            } else {
                "Copiar palavra-chave"
            };
            let invite = style::control_icon(
                ui,
                if recent { Icon::Check } else { Icon::Send },
                label,
                recent,
            );
            if invite.hovered() {
                egui::Area::new(invite.id.with("invite-tooltip"))
                    .order(egui::Order::Tooltip)
                    .pivot(egui::Align2::CENTER_BOTTOM)
                    .fixed_pos(invite.rect.center_top() - Vec2::new(0.0, 5.0))
                    .interactable(false)
                    .show(&ctx, |ui| {
                        egui::Frame::popup(ui.style()).show(ui, |ui| {
                            ui.label(label);
                            if !self.host.options.lan {
                                ui.weak("Botão direito: copiar link completo");
                            }
                        });
                    });
            }
            if self.host.options.lan {
                if invite.clicked() && self.rooms.copy_invite(&ctx) {
                    ui.data_mut(|data| data.insert_temp(copied, Instant::now()));
                }
            } else {
                if invite.clicked() && self.rooms.copy_keyword(&ctx) {
                    ui.data_mut(|data| data.insert_temp(copied, Instant::now()));
                }
                if invite.secondary_clicked() && self.rooms.copy_invite(&ctx) {
                    ui.data_mut(|data| data.insert_temp(copied, Instant::now()));
                }
            }
        });
    }

    fn open_settings(&mut self, tab: SettingsTab) {
        self.rooms.close_participants();
        self.settings
            .get_or_insert_with(|| Settings {
                id: Uuid::new_v4(),
                preferences: self.preferences.clone(),
                tab,
                profile_editor: profile_editor::Editor::new(self.preferences.profile.color),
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

    fn news(&mut self, ctx: &egui::Context) {
        if self.release.saw_news {
            return;
        }
        let response = egui::Modal::new(egui::Id::new("release-news")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("O que há de novo");
            ui.weak(format!("Janjinha {}", env!("CARGO_PKG_VERSION")));
            ui.separator();
            ui.label("• Novo transporte MoQ sobre Iroh QUIC (com fallback automático por relay WebSocket).");
            ui.label("• Prioridade estrita áudio > vídeo, GOPs limpos (sem derretimento) e PCC.");
            ui.label("• Diretório de @usuário e palavras-chave descentralizado via rede Nostr.");
            ui.label("• Opção em Áudio para ignorar o som do Discord ao transmitir o sistema inteiro.");
            ui.add_space(8.0);
            ui.add(primary_button(ui, "Fechar")).clicked()
        });
        if response.inner || response.should_close() {
            if let Err(error) = self.release.dismiss() {
                self.host.log.warn(
                    "app",
                    format_args!("Falha ao salvar aviso de versão · {error}"),
                );
            }
        }
    }

    fn check_updates(&self, ctx: &egui::Context) {
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::updater::check();
            let _ = tx.send(Event::UpdateChecked(result));
            ctx.request_repaint();
        });
    }

    fn start_update(&mut self, ctx: &egui::Context, info: crate::updater::UpdateInfo) {
        let progress = Arc::new(crate::updater::DownloadProgress::default());
        self.update = UpdateState::Downloading {
            info: info.clone(),
            progress: progress.clone(),
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::updater::download_and_install(&info, &progress);
            let _ = tx.send(Event::UpdateInstalled(result));
            ctx.request_repaint();
        });
    }

    fn update_banner(&mut self, ctx: &egui::Context) {
        if matches!(self.update, UpdateState::Idle | UpdateState::Dismissed) {
            return;
        }
        let p = palette(ctx);
        let mut action: Option<UpdateAction> = None;
        egui::TopBottomPanel::top("janjinha-update-banner")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| match &self.update {
                    UpdateState::Available(info) => {
                        ui.label(
                            RichText::new(format!("Nova versão v{} disponível", info.version))
                                .strong(),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon(ui, Icon::Close, "Dispensar aviso", false).clicked() {
                                action = Some(UpdateAction::Dismiss);
                            }
                            let label = if info.can_self_update {
                                "Atualizar agora"
                            } else {
                                "Abrir download"
                            };
                            if ui.add(primary_button(ui, label)).clicked() {
                                action = Some(if info.can_self_update {
                                    UpdateAction::Install(info.clone())
                                } else {
                                    UpdateAction::OpenPage(info.html_url.clone())
                                });
                            }
                        });
                    }
                    UpdateState::Downloading { info, progress } => {
                        let text = match progress.fraction() {
                            Some(frac) => format!(
                                "Baixando Janjinha v{}… {}%",
                                info.version,
                                (frac * 100.0).round() as u32
                            ),
                            None => format!("Baixando Janjinha v{}…", info.version),
                        };
                        ui.label(RichText::new(text).strong());
                        let bar = egui::ProgressBar::new(progress.fraction().unwrap_or(0.0))
                            .desired_width(140.0)
                            .desired_height(8.0);
                        ui.add(bar);
                        ctx.request_repaint_after(Duration::from_millis(120));
                    }
                    UpdateState::Error { info, message } => {
                        ui.colored_label(
                            ui.visuals().error_fg_color,
                            format!("Falha ao atualizar: {message}"),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon(ui, Icon::Close, "Fechar aviso", false).clicked() {
                                action = Some(UpdateAction::Dismiss);
                            }
                            if ui.button("Abrir download").clicked() {
                                action = Some(UpdateAction::OpenPage(info.html_url.clone()));
                            }
                            if info.can_self_update && ui.button("Tentar novamente").clicked() {
                                action = Some(UpdateAction::Install(info.clone()));
                            }
                        });
                    }
                    UpdateState::Idle | UpdateState::Dismissed => {}
                });
            });
        match action {
            Some(UpdateAction::Install(info)) => self.start_update(ctx, info),
            Some(UpdateAction::OpenPage(url)) => crate::updater::open_release_page(&url),
            Some(UpdateAction::Dismiss) => self.update = UpdateState::Dismissed,
            None => {}
        }
    }

    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let mut open_news = false;
        let mut check_now = false;
        let mut close = false;
        let response = egui::Modal::new(egui::Id::new("about-version")).show(ctx, |ui| {
            ui.set_width(340.0);
            ui.heading("Janjinha");
            ui.label(
                RichText::new(format!("Versão {}", env!("CARGO_PKG_VERSION"))).strong(),
            );
            ui.weak(format!(
                "{} · {}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ));
            ui.separator();
            match &self.update {
                UpdateState::Available(info) => {
                    ui.label(format!("Nova versão v{} disponível.", info.version));
                }
                UpdateState::Downloading { info, .. } => {
                    ui.label(format!("Baixando atualização v{}…", info.version));
                }
                UpdateState::Error { message, .. } => {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                UpdateState::Idle | UpdateState::Dismissed => {
                    ui.weak("Você está na versão mais recente verificada.");
                }
            }
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("O que há de novo").clicked() {
                    open_news = true;
                    close = true;
                }
                if ui.button("Verificar atualizações").clicked() {
                    check_now = true;
                }
                if ui.add(primary_button(ui, "Fechar")).clicked() {
                    close = true;
                }
            });
        });
        if response.should_close() || close {
            self.about_open = false;
        }
        if open_news {
            self.release.saw_news = false;
        }
        if check_now {
            if matches!(self.update, UpdateState::Dismissed | UpdateState::Error { .. }) {
                self.update = UpdateState::Idle;
            }
            self.check_updates(ctx);
        }
    }

    fn close_settings(&mut self, ctx: &egui::Context) {
        if self.settings.take().is_some() {
            style::install(ctx, self.preferences.theme);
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
        if !self.closing && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.exit_prompt = Some(ExitPrompt::App);
        }
        self.events(ctx);
        self.friends.poll();
        if self.preferences.nick.is_empty() {
            self.window_header(ctx);
            self.identity(ctx);
            self.news(ctx);
            self.confirm_exit(ctx);
            return;
        }
        if let Some(link) = self.startup_invite.take() {
            self.rooms.open_invite(ctx, &self.preferences.nick, link);
        }
        self.poll(ctx);
        self.watch.update(ctx);
        let sample = self
            .rooms
            .activity(&self.status, self.watch.receiving_count());
        let mut badges = self.activity.tick(sample, &self.host.log);
        if let Err(error) = self.wallet.reward(self.activity.totals(), badges) {
            self.host.log.warn(
                "mercadinho",
                format_args!("Falha ao salvar recompensas · {error}"),
            );
        }
        badges.challenges_completed = self.wallet.completed_challenges();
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
            self.window_header(ctx);
            self.update_banner(ctx);
            if self.rooms.active() {
                self.room_footer(ctx);
                self.rooms.show_active_error(ctx);
            } else {
                self.home_footer(ctx);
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
                    .corner_radius(egui::CornerRadius::ZERO)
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
        self.sync_room_files(ctx);
        self.watch.show_pip(ctx);
        if !self.watch.fullscreen() {
            self.rooms.mini_profile(ctx);
        }
        self.local_actions(ctx);
        if self.transmit_open {
            self.transmit_window(ctx);
        }
        self.shop_window(ctx);
        self.friends_window(ctx);
        self.room_files_window(ctx);
        self.settings_window(ctx);
        self.report_window(ctx);
        self.about_window(ctx);
        self.news(ctx);
        self.confirm_exit(ctx);
        if self.rooms.needs_poll()
            || self.capture_busy
            || self.host_busy
            || self.transmit_open
            || !self.status.broadcasts.is_empty()
        {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
    }
}

fn info_icon_button(ui: &mut egui::Ui, active: bool) -> egui::Response {
    let size = Vec2::splat(30.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let p = palette(ui.ctx());
    if active || response.hovered() {
        let fill = if active { p.accent.gamma_multiply(0.22) } else { p.surface };
        ui.painter().rect_filled(rect, 8.0, fill);
    }
    let color = if active || response.hovered() {
        p.accent
    } else {
        p.subtext
    };
    let center = rect.center();
    let r = 8.5;
    ui.painter()
        .circle_stroke(center, r, egui::Stroke::new(1.5_f32, color));
    ui.painter()
        .circle_filled(center + Vec2::new(0.0, -3.4), 1.1, color);
    ui.painter().line_segment(
        [
            center + Vec2::new(0.0, -0.8),
            center + Vec2::new(0.0, 4.0),
        ],
        egui::Stroke::new(1.6_f32, color),
    );
    response.on_hover_text(format!("Informações da versão (v{})", env!("CARGO_PKG_VERSION")))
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
        let data = std::fs::read(path).ok()?;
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
