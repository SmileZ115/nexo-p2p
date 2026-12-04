use std::path::PathBuf;

use eframe::egui::{self, RichText, Stroke, Vec2};

use anyhow::{Context, Result, ensure};

use janjinha_core::network::advice;

use crate::{
    diagnostics::Diagnostics,
    network,
    preferences::{OpusMode, OpusSettings, Preferences, Theme, VideoEncoder},
    signal,
};

use super::{
    Desktop, Settings, SettingsTab, open_path, primary_button,
    profile_editor::Tab,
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

const NAV_HEIGHT: f32 = 31.0;
const NAV_WIDTH: f32 = 158.0;
const PROFILE_TABS: [(Tab, &str); 5] = [
    (Tab::Identity, "Identidade"),
    (Tab::Nick, "Nick e cores"),
    (Tab::Decorations, "Molduras e placas"),
    (Tab::MiniProfile, "Mini perfil"),
    (Tab::Badges, "Badges"),
];

fn sidebar(ui: &mut egui::Ui, selected: &mut SettingsTab, height: f32) {
    let colors = palette(ui.ctx());
    ui.vertical(|ui| {
        egui::Frame::new()
            .fill(colors.crust)
            .corner_radius(10_u8)
            .inner_margin(7_i8)
            .show(ui, |ui| {
                ui.set_width(NAV_WIDTH);
                ui.spacing_mut().item_spacing.y = 1.0;
                egui::ScrollArea::vertical()
                    .id_salt("settings-sidebar")
                    .max_height(height - 14.0)
                    .min_scrolled_height(height - 14.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        nav_item(ui, selected, SettingsTab::General, "Geral");
                        nav_item(ui, selected, SettingsTab::Profile(Tab::Identity), "Perfil");
                        if matches!(selected, SettingsTab::Profile(_)) {
                            ui.indent("profile-subsections", |ui| {
                                for (page, label) in PROFILE_TABS {
                                    nav_item(ui, selected, SettingsTab::Profile(page), label);
                                }
                            });
                        }
                        for (page, label) in [
                            (SettingsTab::Audio, "Áudio"),
                            (SettingsTab::Video, "Vídeo"),
                            (SettingsTab::Interface, "Interface"),
                        ] {
                            nav_item(ui, selected, page, label);
                        }
                    });
            });
    });
}

fn nav_item(ui: &mut egui::Ui, selected: &mut SettingsTab, page: SettingsTab, label: &str) {
    let active = if label == "Perfil" {
        matches!(selected, SettingsTab::Profile(_))
    } else {
        *selected == page
    };
    let colors = palette(ui.ctx());
    let text = RichText::new(label).color(if active { colors.accent } else { colors.text });
    let button = egui::Button::new(text)
        .min_size(egui::vec2(ui.available_width(), NAV_HEIGHT))
        .selected(active)
        .corner_radius(7_u8);
    if ui.add(button).clicked() {
        *selected = page;
        ui.ctx().request_repaint();
    }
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
        let mut close = false;
        let mut save = false;
        let mut prepare_report = false;
        let mut choose_image = None;
        let screen = ctx.screen_rect();
        let width = (screen.width() - 42.0).clamp(470.0, 730.0);
        let height = (screen.height() - 160.0).clamp(290.0, 555.0);
        egui::Window::new("Configurações")
            .title_bar(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(width)
            .show(ctx, |ui| {
                ui.spacing_mut().interact_size.y = CONTROL_HEIGHT;
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.heading("Configurações");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        close = icon(ui, Icon::Close, "Fechar configurações", false).clicked();
                    });
                });
                ui.add_space(8.0);
                ui.horizontal_top(|ui| {
                    sidebar(ui, &mut settings.tab, height);
                    ui.vertical(|ui| {
                        let content_height = height - 53.0;
                        egui::ScrollArea::vertical()
                            .id_salt(("settings-content", settings.tab))
                            .max_height(content_height)
                            .min_scrolled_height(content_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| match settings.tab {
                                SettingsTab::General => {
                                    prepare_report = general(
                                        ui,
                                        settings,
                                        self.host.log.directory(),
                                        self.preparing_report,
                                    );
                                    direct_connection(ui, self.host.options.lan);
                                }
                                SettingsTab::Profile(tab) => {
                                    choose_image = settings.profile_editor.show(
                                        ui,
                                        &mut settings.preferences,
                                        &self.wallet,
                                        self.avatar_loading,
                                        tab,
                                    );
                                }
                                SettingsTab::Audio => audio(
                                    ui,
                                    &mut settings.preferences.opus,
                                    &mut settings.preferences.ignore_discord_audio,
                                ),
                                SettingsTab::Video => video(ui, &mut settings.preferences),
                                SettingsTab::Interface => interface(ui, &mut settings.preferences),
                            });
                        ui.separator();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            save = ui.add(primary_button(ui, "Salvar")).clicked();
                        });
                    });
                });
                if let Some(error) = &settings.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        if save {
            match save_settings(
                settings,
                &mut self.preferences,
                &self.wallet,
                &self.host.log,
            ) {
                Ok(()) => close = true,
                Err(error) => settings.error = Some(error.to_string()),
            }
        }
        if close {
            self.close_settings(ctx);
            return;
        }
        if let Some(kind) = choose_image {
            let id = settings.id;
            self.choose_profile_image(ctx, Some(id), kind);
        }
        if prepare_report {
            self.prepare_diagnostic(ctx);
        }
    }
}

fn save_settings(
    settings: &mut Settings,
    active: &mut Preferences,
    wallet: &super::economy::Wallet,
    log: &Diagnostics,
) -> Result<()> {
    let prefs = &mut settings.preferences;
    prefs.nick = signal::nickname(&prefs.nick).context("Informe um nick para salvar o perfil.")?;
    ensure!(
        settings.profile_editor.valid_hex(),
        "Informe uma cor HEX no formato #RRGGBB."
    );
    prefs.profile.normalize();
    ensure!(
        wallet.allows(&prefs.profile),
        "Desbloqueie os itens no Mercadinho antes de equipar."
    );
    if let Some(code) = &mut prefs.creator_code {
        *code = code.trim().to_owned();
        if code.is_empty() {
            prefs.creator_code = None;
        } else {
            ensure!(
                crate::profile::creator_secret(code).is_some(),
                "Código de ativação do criador inválido."
            );
        }
    }
    if let Some(turn) = &mut prefs.turn {
        *turn = turn.trim().to_owned();
        if turn.is_empty() {
            prefs.turn = None;
        } else {
            ensure!(
                crate::preferences::valid_turn(turn),
                "Use um endereço TURN válido que comece com turn:// ou turns://."
            );
        }
    }
    prefs.log_directory =
        (!settings.log_input.trim().is_empty()).then(|| PathBuf::from(settings.log_input.trim()));
    if active.log_directory != prefs.log_directory || log.directory().is_none() {
        log.change_directory(prefs.log_directory.as_deref())
            .context("Falha ao abrir a pasta de logs")?;
    }
    if let Some(endpoint) = &mut prefs.directory {
        *endpoint = endpoint.trim().to_owned();
        if endpoint.is_empty() {
            prefs.directory = None;
        } else {
            crate::directory::validate_endpoint(endpoint)
                .context("Informe um endereço HTTPS válido para o diretório.")?;
        }
    }
    crate::media::set_saved_turn(prefs.turn.clone());
    crate::directory::set_saved_endpoint(prefs.directory.clone());
    active.clone_from(prefs);
    active
        .save()
        .context("Configurações aplicadas à sessão. Falha ao salvar no disco")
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
        ui.checkbox(
            &mut settings.preferences.forward_streams,
            "Repassar transmissões para amigos sem conexão direta",
        )
        .on_hover_text(
            "Quando um amigo não consegue conexão direta com quem transmite, este \
             aplicativo pode repassar a transmissão que você já está assistindo. \
             Usa o seu upload para uma cópia.",
        );
    });
    section(ui, "", |ui| {
        ui.collapsing("Configurações avançadas", |ui| {
            ui.label("Diretório de contas e convites");
            ui.add(
                text(
                    settings
                        .preferences
                        .directory
                        .get_or_insert_with(String::new),
                )
                .desired_width(290.0)
                .hint_text("https://janjinha-directory.arthuuu.workers.dev"),
            );
            ui.weak("Usado para nomes de usuário e palavras-chave de convite.");
            ui.label("Servidor TURN opcional");
            ui.add(
                text(settings.preferences.turn.get_or_insert_with(String::new))
                    .password(true)
                    .hint_text("turns://usuario:senha@servidor:5349")
                    .char_limit(2048)
                    .desired_width(f32::INFINITY),
            );
        });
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

/// What the network check found and what the user can change for more
/// friends to connect directly instead of through the relay.
fn direct_connection(ui: &mut egui::Ui, lan: bool) {
    section(ui, "Conexão direta", |ui| {
        if lan {
            ui.weak("No modo LAN a conexão é sempre direta.");
            return;
        }
        let Some(facts) = network::facts() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Verificando a rede…");
            });
            return;
        };
        ui.label(format!("IPv6: {}", network::ipv6_label(facts.ipv6())));
        ui.label(format!("Roteador: {}", network::nat_label(facts.nat())));
        if let Some(port) = facts.port_v4 {
            ui.label(format!("Porta UDP de mídia: {port}"));
        }
        ui.label(format!(
            "Porta aberta para amigos: {}",
            network::port_label(facts.port_mapping())
        ));
        ui.label(format!(
            "Na frente do roteador: {}",
            network::upstream_label(facts.upstream())
        ));
        let tips = advice(&facts);
        if tips.is_empty() {
            ui.weak("Nada a mudar: com IPv6 nativo, amigos que também têm IPv6 conectam direto.");
        }
        for tip in tips {
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().warn_fg_color, network::advice_text(tip));
        }
    });
}

fn audio(ui: &mut egui::Ui, opus: &mut OpusSettings, ignore_discord_audio: &mut bool) {
    section(ui, "Captura de áudio", |ui| {
        ui.checkbox(
            ignore_discord_audio,
            "Ignorar áudio do Discord ao transmitir o som do sistema",
        );
        ui.weak(
            "Evita retorno de chamadas do Discord/Vesktop quando você transmite o sistema inteiro.",
        );
    });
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

fn interface(ui: &mut egui::Ui, preferences: &mut Preferences) {
    let theme = &mut preferences.theme;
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
    section(ui, "Botões da janela", |ui| {
        let value = &mut preferences.window_buttons;
        select("window-buttons")
            .selected_text(value.label())
            .show_ui(ui, |ui| {
                for choice in crate::preferences::WindowButtons::ALL {
                    ui.selectable_value(value, choice, choice.label());
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_settings_entry_points_draw_the_sidebar_in_a_horizontal_modal() {
        for page in [
            SettingsTab::General,
            SettingsTab::Profile(Tab::Identity),
            SettingsTab::Audio,
            SettingsTab::Video,
            SettingsTab::Interface,
        ] {
            let ctx = egui::Context::default();
            let mut selected = page;
            let result = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(620.0, 490.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.horizontal_top(|ui| {
                            sidebar(ui, &mut selected, 330.0);
                            ui.vertical(|ui| ui.label("Conteúdo da seção"));
                        });
                    });
                },
            );
            for label in ["Geral", "Identidade", "Mini perfil", "Conteúdo da seção"] {
                let visible = result.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
                });
                assert_eq!(
                    visible,
                    !matches!(label, "Identidade" | "Mini perfil")
                        || matches!(page, SettingsTab::Profile(_)),
                    "visibilidade de {label} em {page:?}"
                );
            }
            assert_eq!(selected, page);
        }
    }
}
