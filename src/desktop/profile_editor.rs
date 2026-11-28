use eframe::egui::{self, Color32, Rect, RichText, Sense, Stroke, Vec2};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    preferences::Preferences,
    profile::{
        AvatarFrame, BIO_LIMIT, HiddenBadges, Nameplate, NickEffect, NickFont, PRONOUNS_LIMIT,
        Profile, STATUS_LIMIT,
    },
};

use super::{avatar, profile_ui, style::palette};

#[derive(Clone, Copy, Default, PartialEq)]
enum Tab {
    #[default]
    Identity,
    Nick,
    Decorations,
    Visibility,
}

#[derive(Default)]
pub(super) struct Editor {
    tab: Tab,
    hex: String,
    avatar: avatar::ImageCache,
}

impl Editor {
    pub fn new(color: Option<[u8; 3]>) -> Self {
        Self {
            hex: color.map_or_else(String::new, format_hex),
            ..Default::default()
        }
    }

    pub fn valid_hex(&self) -> bool {
        self.hex.trim().is_empty() || parse_hex(&self.hex).is_some()
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        prefs: &mut Preferences,
        loading: bool,
    ) -> Option<avatar::ImageKind> {
        ui.horizontal_wrapped(|ui| {
            for (tab, label) in [
                (Tab::Identity, "Identidade"),
                (Tab::Nick, "Nick e cores"),
                (Tab::Decorations, "Molduras e placas"),
                (Tab::Visibility, "Visibilidade"),
            ] {
                ui.selectable_value(&mut self.tab, tab, label);
            }
        });
        ui.add_space(8.0);
        let mut image = None;
        match self.tab {
            Tab::Identity => {
                ui.horizontal(|ui| {
                    ui.label("Nick");
                    ui.weak(format!(
                        "{}/{}",
                        prefs.nick.graphemes(true).count(),
                        crate::signal::NICK_LIMIT
                    ));
                });
                if ui
                    .add(egui::TextEdit::singleline(&mut prefs.nick).char_limit(96))
                    .changed()
                {
                    prefs.nick = prefs
                        .nick
                        .graphemes(true)
                        .take(crate::signal::NICK_LIMIT)
                        .collect();
                }
                ui.horizontal_wrapped(|ui| {
                    ui.vertical(|ui| {
                        ui.label("Pronomes");
                        ui.add(
                            egui::TextEdit::singleline(&mut prefs.profile.pronouns)
                                .char_limit(PRONOUNS_LIMIT)
                                .desired_width(135.0)
                                .hint_text("Opcional"),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.label("Status");
                        ui.add(
                            egui::TextEdit::singleline(&mut prefs.profile.status)
                                .char_limit(STATUS_LIMIT)
                                .desired_width(225.0)
                                .hint_text("Opcional"),
                        );
                    });
                });
                ui.label("Tag");
                ui.horizontal(|ui| {
                    super::emotes::picker(ui, &mut prefs.profile.tag.emote);
                    if ui
                        .add(
                            egui::TextEdit::singleline(&mut prefs.profile.tag.text)
                                .desired_width(110.0)
                                .char_limit(48)
                                .hint_text("Até 5 caracteres"),
                        )
                        .changed()
                    {
                        prefs.profile.tag.text =
                            prefs.profile.tag.text.graphemes(true).take(5).collect();
                    }
                });
                ui.label("Bio");
                ui.add(
                    egui::TextEdit::multiline(&mut prefs.profile.bio)
                        .char_limit(BIO_LIMIT)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
                ui.separator();
                for (kind, bytes) in [
                    (avatar::ImageKind::Avatar, &mut prefs.avatar),
                    (avatar::ImageKind::Banner, &mut prefs.banner),
                ] {
                    if avatar::controls(ui, bytes, loading, kind) {
                        image = Some(kind);
                    }
                }
            }
            Tab::Nick => {
                ui.label(RichText::new("Fonte").strong());
                ui.horizontal_wrapped(|ui| {
                    for &font in NickFont::ALL {
                        let preview = Profile {
                            font,
                            color: prefs.profile.color,
                            ..Default::default()
                        };
                        if tile(
                            ui,
                            Vec2::new(105.0, 64.0),
                            prefs.profile.font == font,
                            |ui| {
                                profile_ui::nick(ui, &preview, "Gg", "", 23.0, Sense::hover());
                                ui.weak(font.label());
                            },
                        ) {
                            prefs.profile.font = font;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Efeito").strong());
                ui.horizontal_wrapped(|ui| {
                    for &effect in NickEffect::ALL {
                        let preview = Profile {
                            color: prefs.profile.color,
                            effect,
                            ..Default::default()
                        };
                        let label = if effect == NickEffect::Default {
                            "Sólido"
                        } else {
                            effect.label()
                        };
                        if tile(
                            ui,
                            Vec2::new(105.0, 44.0),
                            prefs.profile.effect == effect,
                            |ui| {
                                ui.add_space(8.0);
                                profile_ui::nick(ui, &preview, label, "", 14.0, Sense::hover());
                            },
                        ) {
                            prefs.profile.effect = effect;
                        }
                    }
                });
                ui.add_space(8.0);
                self.colors(ui, &mut prefs.profile.color);
                if prefs.profile.effect == NickEffect::Prismatic {
                    ui.add_space(8.0);
                    prism_colors(ui, &mut prefs.profile);
                }
                ui.add_space(8.0);
                profile_ui::nick(
                    ui,
                    &prefs.profile,
                    sample_nick(&prefs.nick),
                    "",
                    23.0,
                    Sense::hover(),
                );
            }
            Tab::Decorations => {
                ui.label(RichText::new("Moldura de avatar").strong());
                ui.horizontal_wrapped(|ui| {
                    for &frame in AvatarFrame::ALL {
                        if tile(
                            ui,
                            Vec2::new(105.0, 74.0),
                            prefs.profile.avatar_frame == frame,
                            |ui| {
                                avatar::show(
                                    ui,
                                    prefs.avatar.as_deref(),
                                    &mut self.avatar,
                                    42.0,
                                    frame,
                                    Sense::hover(),
                                );
                                ui.weak(frame.label());
                            },
                        ) {
                            prefs.profile.avatar_frame = frame;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Placa de identificação").strong());
                let width = (ui.available_width() - 8.0) / 2.0;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 7.0);
                    for &plate in Nameplate::ALL {
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(width, 58.0), Sense::click());
                        let colors = palette(ui.ctx());
                        if plate == Nameplate::Default {
                            ui.painter().rect_filled(rect, 10.0, colors.mantle);
                            ui.painter().rect_stroke(
                                rect,
                                10.0,
                                Stroke::new(1.0_f32, colors.border),
                                egui::StrokeKind::Inside,
                            );
                        }
                        profile_ui::nameplate(ui, rect, plate, response.hovered());
                        if prefs.profile.nameplate == plate {
                            ui.painter().rect_stroke(
                                rect,
                                10.0,
                                Stroke::new(1.4_f32, colors.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let mut content = rect.shrink2(Vec2::new(9.0, 5.0));
                        if plate != Nameplate::Default {
                            content.max.x -= 38.0;
                        }
                        let mut child = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(content)
                                .layout(egui::Layout::left_to_right(egui::Align::Center)),
                        );
                        child.set_clip_rect(ui.clip_rect().intersect(content));
                        avatar::show(
                            &mut child,
                            prefs.avatar.as_deref(),
                            &mut self.avatar,
                            30.0,
                            prefs.profile.avatar_frame,
                            Sense::hover(),
                        );
                        child.vertical(|ui| {
                            ui.add(
                                egui::Label::new(RichText::new(plate.label()).size(11.0).weak())
                                    .selectable(false),
                            );
                            profile_ui::nick(
                                ui,
                                &prefs.profile,
                                sample_nick(&prefs.nick),
                                "",
                                14.0,
                                Sense::hover(),
                            );
                        });
                        if response.on_hover_text(plate.label()).clicked() {
                            prefs.profile.nameplate = plate;
                        }
                    }
                });
                ui.add_space(8.0);
                ui.label(RichText::new("Fundo do mini perfil").strong());
                ui.horizontal_wrapped(|ui| {
                    if let Some(colors) = &mut prefs.profile.card_colors {
                        ui.label("Cartão");
                        ui.color_edit_button_srgb(&mut colors[0]);
                        ui.label("Atrás do banner");
                        ui.color_edit_button_srgb(&mut colors[1]);
                        if ui.button("Usar o tema").clicked() {
                            prefs.profile.card_colors = None;
                        }
                    } else if ui.button("Personalizar fundo").clicked() {
                        prefs.profile.card_colors = Some([[84, 61, 135], [63, 122, 164]]);
                    }
                });
            }
            Tab::Visibility => {
                ui.label(RichText::new("Badges no mini perfil").strong());
                let badges = &mut prefs.profile.hidden_badges;
                for (hidden, name) in [
                    (&mut badges.broadcast, "Transmissão"),
                    (&mut badges.watch, "Audiência"),
                    (&mut badges.owner, "Dono da sala"),
                    (&mut badges.creator, "Criador do Janjinha"),
                ] {
                    let mut shown = !*hidden;
                    ui.checkbox(&mut shown, name);
                    *hidden = !shown;
                }
                prefs.profile.hide_badges = *badges == HiddenBadges::ALL;
                ui.separator();
                let mut show_date = !prefs.hide_member_since;
                ui.checkbox(
                    &mut show_date,
                    "Mostrar desde quando sou membro do Janjinha",
                );
                prefs.hide_member_since = !show_date;
                if let Some(date) = prefs.first_profile_date.filter(|_| show_date) {
                    ui.weak(format!(
                        "Membro do Janjinha desde {}",
                        date.format("%d/%m/%Y")
                    ));
                }
                ui.separator();
                ui.collapsing("Badge de criador", |ui| {
                    ui.add(
                        egui::TextEdit::singleline(
                            prefs.creator_code.get_or_insert_with(String::new),
                        )
                        .password(true)
                        .hint_text("Código privado de ativação")
                        .char_limit(64),
                    );
                });
            }
        }
        image
    }

    fn colors(&mut self, ui: &mut egui::Ui, current: &mut Option<[u8; 3]>) {
        const COLORS: [([u8; 3], &str); 10] = [
            ([143, 92, 255], "Violeta"),
            ([58, 233, 141], "Verde"),
            ([51, 173, 248], "Azul"),
            ([226, 71, 235], "Magenta"),
            ([248, 68, 128], "Rosa"),
            ([255, 101, 91], "Coral"),
            ([255, 201, 86], "Dourado"),
            ([88, 225, 219], "Turquesa"),
            ([250, 245, 255], "Branco"),
            ([177, 186, 211], "Cinza"),
        ];
        ui.label(RichText::new("Cor do nick").strong());
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(current.is_none(), "Tema").clicked() {
                *current = None;
                self.hex.clear();
            }
            for (color, label) in COLORS {
                let (rect, response) = ui.allocate_exact_size(Vec2::splat(27.0), Sense::click());
                ui.painter().rect_filled(
                    rect,
                    5.0,
                    Color32::from_rgb(color[0], color[1], color[2]),
                );
                if *current == Some(color) || response.hovered() {
                    ui.painter().rect_stroke(
                        rect.expand(1.0),
                        6.0,
                        Stroke::new(1.5_f32, palette(ui.ctx()).accent),
                        egui::StrokeKind::Outside,
                    );
                }
                if response.on_hover_text(label).clicked() {
                    *current = Some(color);
                    self.hex = format_hex(color);
                }
            }
        });
        ui.horizontal(|ui| {
            let default = palette(ui.ctx()).text.to_array();
            let mut color = current.unwrap_or([default[0], default[1], default[2]]);
            if ui.color_edit_button_srgb(&mut color).changed() {
                *current = Some(color);
                self.hex = format_hex(color);
            }
            if ui
                .add(
                    egui::TextEdit::singleline(&mut self.hex)
                        .desired_width(100.0)
                        .char_limit(7)
                        .hint_text("#RRGGBB"),
                )
                .changed()
            {
                if self.valid_hex() {
                    *current = parse_hex(&self.hex);
                }
            }
            if !self.valid_hex() {
                ui.colored_label(ui.visuals().error_fg_color, "HEX inválido");
            }
        });
    }
}

fn prism_colors(ui: &mut egui::Ui, profile: &mut Profile) {
    const PALETTES: [(&str, [[u8; 3]; 3]); 3] = [
        (
            "Pôr do sol",
            [[254, 224, 123], [251, 114, 100], [221, 102, 197]],
        ),
        ("Oceano", [[105, 241, 192], [96, 184, 251], [180, 147, 255]]),
        (
            "Frutas",
            [[250, 154, 213], [237, 111, 134], [254, 214, 139]],
        ),
    ];
    ui.label(RichText::new("Cores do prisma").strong());
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(profile.prism_colors.is_none(), "Arco-íris")
            .clicked()
        {
            profile.prism_colors = None;
        }
        for (name, colors) in PALETTES {
            if ui
                .selectable_label(profile.prism_colors == Some(colors), name)
                .clicked()
            {
                profile.prism_colors = Some(colors);
            }
        }
        if profile.prism_colors.is_none() && ui.button("Personalizar").clicked() {
            profile.prism_colors = Some(PALETTES[1].1);
        }
    });
    if let Some(colors) = &mut profile.prism_colors {
        ui.horizontal(|ui| {
            for (index, color) in colors.iter_mut().enumerate() {
                ui.color_edit_button_srgb(color)
                    .on_hover_text(format!("Cor {}", index + 1));
            }
        });
    }
}

fn tile(
    ui: &mut egui::Ui,
    size: Vec2,
    selected: bool,
    contents: impl FnOnce(&mut egui::Ui),
) -> bool {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let p = palette(ui.ctx());
    ui.painter().rect_filled(
        rect,
        8.0,
        if response.hovered() {
            p.surface
        } else {
            p.mantle
        },
    );
    ui.painter().rect_stroke(
        rect,
        8.0,
        Stroke::new(1.0_f32, if selected { p.accent } else { p.border }),
        egui::StrokeKind::Inside,
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(
                rect.min + Vec2::new(4.0, 6.0),
                rect.max - Vec2::new(4.0, 2.0),
            ))
            .layout(egui::Layout::top_down(egui::Align::Center)),
    );
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    contents(&mut child);
    response.clicked()
}

fn sample_nick(nick: &str) -> &str {
    if nick.trim().is_empty() {
        "Seu nick"
    } else {
        nick
    }
}

fn format_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn parse_hex(value: &str) -> Option<[u8; 3]> {
    let value = value.trim();
    let digits = value.strip_prefix('#').unwrap_or(value);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let rgb = u32::from_str_radix(digits, 16).ok()?;
    Some([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_accepts_mixed_case_and_rejects_partial_input() {
        assert_eq!(parse_hex("#A0b1C2"), Some([160, 177, 194]));
        assert_eq!(parse_hex("12FF00"), Some([18, 255, 0]));
        assert_eq!(parse_hex("#FFF"), None);
        assert_eq!(parse_hex("#zz0000"), None);
        assert_eq!(parse_hex("#é1234"), None);
    }
}
