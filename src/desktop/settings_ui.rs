use std::path::PathBuf;

use eframe::egui::{self, RichText, Stroke, Vec2};

use crate::{
    preferences::{OpusMode, OpusSettings, Preferences, Theme, VideoEncoder},
    signal,
};

use super::{
    Desktop, Event, Settings, SettingsTab, open_path, primary_button,
    style::{self, Icon, icon, palette},
};

pub(super) const CONTROL_HEIGHT: f32 = 34.0;

pub(super) fn section<T>(
    ui: &mut egui::Ui,
    title: &str,
    content: impl FnOnce(&mut egui::Ui) -> T,
) -> T {
    let p = palette(ui.ctx());
    let width = ui.available_width();
    egui::Frame::new()
        .fill(p.mantle)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(13_u8)
        .inner_margin(13_i8)
        .show(ui, |ui| {
            ui.set_min_width((width - 28.0).max(0.0));
            if !title.is_empty() {
                ui.label(RichText::new(title).size(16.0).strong().color(p.text));
                ui.add_space(4.0);
            }
            content(ui)
        })
        .inner
}

pub(super) fn tabs<T: PartialEq + Copy>(
    ui: &mut egui::Ui,
    selected: &mut T,
    choices: &[(T, &str)],
) {
    let p = palette(ui.ctx());
    egui::Frame::new()
        .fill(p.crust)
        .corner_radius(11_u8)
        .inner_margin(4_i8)
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for &(tab, label) in choices {
                    let active = *selected == tab;
                    let mut button = egui::Button::new(RichText::new(label).color(if active {
                        p.accent
                    } else {
                        p.subtext
                    }))
                    .min_size(egui::vec2(0.0, CONTROL_HEIGHT))
                    .corner_radius(8_u8);
                    if active {
                        button = button
                            .fill(p.surface)
                            .stroke(Stroke::new(1.0_f32, p.border));
                    }
                    if ui.add(button).clicked() {
                        *selected = tab;
                    }
                }
            });
        });
}

pub(super) fn text(value: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(value)
        .min_size(egui::vec2(0.0, CONTROL_HEIGHT))
        .margin(egui::Margin::symmetric(9, 7))
}

fn select(id: &'static str) -> egui::ComboBox {
    egui::ComboBox::from_id_salt(id).width(220.0)
}

impl Desktop {
    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        let mut open = true;
        let mut saved = false;
        let mut prepare_report = false;
        let mut choose_image = None;
        egui::Window::new("Configurações")
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(540.0)
            .show(ctx, |ui| {
                ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
                ui.set_width(540.0_f32.min((ctx.screen_rect().width() - 36.0).max(250.0)));
                ui.horizontal(|ui| {
                    ui.heading("Configurações");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if icon(ui, Icon::Close, "Fechar configurações", false).clicked() {
                            open = false;
                        }
                    });
                });
                ui.add_space(4.0);
                tabs(ui, &mut settings.tab, &[
                    (SettingsTab::General, "Geral"), (SettingsTab::Profile, "Perfil"),
                    (SettingsTab::Audio, "Áudio"), (SettingsTab::Video, "Vídeo"),
                    (SettingsTab::Interface, "Interface"),
                ]);
                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .id_salt(("settings-content", settings.tab as u8))
                    .max_height((ctx.screen_rect().height() - 190.0).max(175.0))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        match settings.tab {
                            SettingsTab::General => {
                                prepare_report = general(ui, settings, self.host.log.directory(), self.preparing_report);
                            }
                            SettingsTab::Profile => {
                                choose_image = settings.profile_editor.show(ui, &mut settings.preferences, self.avatar_loading);
                            }
                            SettingsTab::Audio => audio(ui, &mut settings.preferences.opus),
                            SettingsTab::Video => video(ui, &mut settings.preferences),
                            SettingsTab::Interface => interface(ui, &mut settings.preferences.theme),
                        }
                    });
                ui.separator();
                if ui.add(primary_button(ui, "Salvar")).clicked() {
                    let Some(nick) = signal::nickname(&settings.preferences.nick) else {
                        settings.error = Some("Informe um nick para salvar o perfil.".into());
                        return;
                    };
                    settings.preferences.nick = nick;
                    if !settings.profile_editor.valid_hex() {
                        settings.error = Some("Informe uma cor HEX no formato #RRGGBB.".into());
                        return;
                    }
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
}

fn general(
    ui: &mut egui::Ui,
    settings: &mut Settings,
    log: Option<PathBuf>,
    preparing: bool,
) -> bool {
    section(ui, "Salas", |ui| {
        ui.checkbox(
            &mut settings.preferences.auto_watch,
            "Entrar automaticamente nas transmissões da sala",
        );
        ui.checkbox(
            &mut settings.preferences.room_sounds,
            "Sons de entrada e saída",
        );
    });
    section(ui, "Rede", |ui| {
        ui.label("Servidor TURN opcional");
        ui.add(
            text(settings.preferences.turn.get_or_insert_with(String::new))
                .password(true)
                .hint_text("turns://usuario:senha@servidor:5349")
                .char_limit(2048)
                .desired_width(f32::INFINITY),
        );
    });
    section(ui, "Diagnóstico", |ui| {
        if let Some(path) = log {
            ui.weak(path.to_string_lossy());
            ui.horizontal_wrapped(|ui| {
                if ui.button("Abrir pasta de logs").clicked() {
                    settings.error = open_path(&path)
                        .err()
                        .map(|error| format!("Falha ao abrir a pasta de logs · {error}"));
                }
                if ui.button("Copiar caminho").clicked() {
                    ui.ctx().copy_text(path.to_string_lossy().into_owned());
                }
            });
        } else {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "Gravação em arquivo indisponível.",
            );
        }
        ui.add(
            text(&mut settings.log_input)
                .hint_text("Pasta padrão")
                .desired_width(f32::INFINITY),
        );
        ui.horizontal_wrapped(|ui| {
            if ui.button("Usar pasta padrão").clicked() {
                settings.log_input.clear();
            }
            let report = ui
                .add_enabled(!preparing, egui::Button::new("Preparar relatório"))
                .clicked();
            if preparing {
                ui.spinner();
            }
            report
        })
        .inner
    })
}

fn audio(ui: &mut egui::Ui, opus: &mut OpusSettings) {
    section(ui, "Codificação Opus · 48 kHz", |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut opus.mode, OpusMode::Music, "Mídia");
            ui.radio_value(&mut opus.mode, OpusMode::Voice, "Voz");
        });
        ui.add(
            egui::Slider::new(&mut opus.kbps, 24..=256)
                .suffix(" kb/s")
                .text("Bitrate de áudio"),
        );
    });
    section(ui, "Reprodução e transmissão", |ui| {
        ui.checkbox(&mut opus.stereo, "Som estéreo");
        ui.checkbox(&mut opus.fec, "Correção de perda de pacotes (FEC)");
        ui.checkbox(&mut opus.dtx, "Reduzir envio em silêncio (DTX)");
    });
}

fn video(ui: &mut egui::Ui, prefs: &mut Preferences) {
    section(ui, "Codificador de vídeo", |ui| {
        select("video-codec")
            .selected_text(prefs.encoder.label())
            .show_ui(ui, |ui| {
                for option in VideoEncoder::ALL {
                    ui.selectable_value(&mut prefs.encoder, option, option.label());
                }
            });
        ui.add_enabled(
            prefs.encoder == VideoEncoder::Automatic,
            egui::Checkbox::new(&mut prefs.hardware, "Preferir aceleração de hardware"),
        );
        ui.weak(if cfg!(target_os = "linux") {
            "Automático usa H.264 por VA-API quando disponível e VP8 nos demais casos."
        } else {
            "Automático tenta H.264 por AMD AMF ou Media Foundation e usa VP8 se necessário."
        });
    });
}

fn interface(ui: &mut egui::Ui, theme: &mut Theme) {
    section(ui, "Tema da interface", |ui| {
        let previous = *theme;
        select("theme")
            .selected_text(theme.label())
            .show_ui(ui, |ui| {
                for option in Theme::ALL {
                    ui.selectable_value(theme, option, option.label());
                }
            });
        if previous != *theme {
            style::install(ui.ctx(), *theme);
        }
    });
}
