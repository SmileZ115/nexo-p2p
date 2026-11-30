use eframe::egui::{self, Color32, Rect, RichText, Sense, Stroke, Vec2};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    preferences::Preferences,
    profile::{
        AvatarFrame, BIO_LIMIT, Faction, HiddenBadges, Nameplate, NickEffect, NickFont,
        PRONOUNS_LIMIT, Profile, STATUS_LIMIT,
        recognition::{Grants, Role},
    },
};

use super::{
    avatar, identity_art, profile_ui,
    settings_ui::{section, text},
    style::palette,
};

const QUIZ: [(&str, [&str; 4]); 5] = [
    (
        "O que você faz quando a sala está quieta?",
        [
            "Invento uma atividade para o grupo",
            "Proponho um desafio com um objetivo claro",
            "Procuro algo diferente para explorar",
            "Chamo quem ainda não falou para participar",
        ],
    ),
    (
        "Que papel você prefere em um projeto?",
        [
            "Imaginar o conceito e dar forma às ideias",
            "Assumir as partes difíceis e terminar o que comecei",
            "Testar caminhos que ninguém tentou ainda",
            "Conectar as pessoas e ajudar quem precisar",
        ],
    ),
    (
        "O plano deu errado. O que você faz primeiro?",
        [
            "Improviso uma solução criativa",
            "Divido o problema em etapas e parto para a ação",
            "Investigo o que aconteceu e mudo de estratégia",
            "Escuto o grupo para resolvermos juntos",
        ],
    ),
    (
        "Qual elogio mais combina com você?",
        [
            "Você sempre traz uma ideia original",
            "Você continua mesmo quando fica difícil",
            "Você percebe oportunidades que passam batidas",
            "Com você, todo mundo se sente parte do grupo",
        ],
    ),
    (
        "O que tornaria uma noite em grupo memorável?",
        [
            "Criarmos algo engraçado para lembrar depois",
            "Superarmos um desafio que parecia impossível",
            "Descobrirmos um jogo que ninguém conhecia",
            "Reunirmos gente querida para conversar sem pressa",
        ],
    ),
];

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(super) enum Tab {
    #[default]
    Identity,
    Nick,
    Decorations,
    MiniProfile,
    Badges,
}

#[derive(Default)]
pub(super) struct Editor {
    hex: String,
    avatar: avatar::ImageCache,
    banner: avatar::ImageCache,
    answers: Vec<Faction>,
    quiz_open: bool,
    badge_code: String,
    recipient: String,
    badge_notice: Option<(bool, String)>,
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
        wallet: &super::economy::Wallet,
        loading: bool,
        tab: Tab,
    ) -> Option<avatar::ImageKind> {
        use super::economy::Item;
        let mut image = None;
        match tab {
            Tab::Identity => section(ui, "Identidade", |ui| {
                ui.horizontal(|ui| {
                    ui.label("Nick");
                    ui.weak(format!(
                        "{}/{}",
                        prefs.nick.graphemes(true).count(),
                        crate::signal::NICK_LIMIT
                    ));
                });
                if ui.add(text(&mut prefs.nick).char_limit(96)).changed() {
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
                            text(&mut prefs.profile.pronouns)
                                .char_limit(PRONOUNS_LIMIT)
                                .desired_width(135.0)
                                .hint_text("Opcional"),
                        );
                    });
                    ui.vertical(|ui| {
                        ui.label("Status");
                        ui.add(
                            text(&mut prefs.profile.status)
                                .char_limit(STATUS_LIMIT)
                                .desired_width(225.0)
                                .hint_text("Opcional"),
                        );
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    for pronouns in [
                        "ele/dele",
                        "ela/dela",
                        "he/him",
                        "she/her",
                        "elu/delu",
                        "they/them",
                    ] {
                        if ui
                            .selectable_label(prefs.profile.pronouns == pronouns, pronouns)
                            .clicked()
                        {
                            prefs.profile.pronouns = pronouns.into();
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label("Tag");
                ui.horizontal(|ui| {
                    super::emotes::picker(ui, &mut prefs.profile.tag.emote);
                    if ui
                        .add(
                            text(&mut prefs.profile.tag.text)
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
            }),
            Tab::Nick => {
                section(ui, "Aparência do nick", |ui| {
                    ui.label(RichText::new("Fonte").strong());
                    let mut locked_fonts = false;
                    ui.horizontal_wrapped(|ui| {
                        for &font in NickFont::ALL {
                            let owned = wallet.owns(Item::Font(font));
                            if !owned && prefs.profile.font != font {
                                locked_fonts = true;
                                continue;
                            }
                            let preview = Profile {
                                font,
                                color: prefs.profile.color,
                                ..Default::default()
                            };
                            if tile(
                                ui,
                                Vec2::new(105.0, 64.0),
                                prefs.profile.font == font,
                                owned,
                                |ui| {
                                    profile_ui::nick(ui, &preview, "Gg", "", 23.0, Sense::hover());
                                    ui.weak(font.label());
                                },
                            ) {
                                prefs.profile.font = font;
                            }
                        }
                    });
                    if locked_fonts {
                        ui.weak("Compre mais fontes no Mercadinho.");
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new("Efeito").strong());
                    let mut locked_effects = false;
                    ui.horizontal_wrapped(|ui| {
                        for &effect in NickEffect::ALL {
                            let owned = wallet.owns(Item::Effect(effect));
                            if !owned && prefs.profile.effect != effect {
                                locked_effects = true;
                                continue;
                            }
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
                                owned,
                                |ui| {
                                    ui.add_space(8.0);
                                    profile_ui::nick(ui, &preview, label, "", 14.0, Sense::hover());
                                },
                            ) {
                                prefs.profile.effect = effect;
                            }
                        }
                    });
                    if locked_effects {
                        ui.weak("Compre mais efeitos no Mercadinho.");
                    }
                    ui.add_space(8.0);
                    self.colors(ui, &mut prefs.profile.color, wallet);
                    if prefs.profile.effect == NickEffect::Prismatic {
                        ui.add_space(8.0);
                        if wallet.owns(Item::CustomColor) {
                            prism_colors(ui, &mut prefs.profile);
                        } else {
                            ui.weak("Desbloqueie Cor HEX personalizada para escolher as cores do prisma.");
                        }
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
                })
            }
            Tab::Decorations => section(ui, "Molduras e placas", |ui| {
                ui.label(RichText::new("Moldura de avatar").strong());
                let mut locked_frames = false;
                ui.horizontal_wrapped(|ui| {
                    for &frame in AvatarFrame::ALL {
                        let owned = wallet.owns(Item::Frame(frame));
                        if !owned && prefs.profile.avatar_frame != frame {
                            locked_frames = true;
                            continue;
                        }
                        if tile(
                            ui,
                            Vec2::new(105.0, 74.0),
                            prefs.profile.avatar_frame == frame,
                            owned,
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
                if locked_frames {
                    ui.weak("Compre mais molduras no Mercadinho.");
                }
                ui.add_space(8.0);
                ui.label(RichText::new("Placa de identificação").strong());
                let width = (ui.available_width() - 8.0) / 2.0;
                let mut locked_plates = false;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 7.0);
                    for &plate in Nameplate::ALL {
                        let unlocked = wallet.owns(Item::Plate(plate));
                        if !unlocked && prefs.profile.nameplate != plate {
                            locked_plates = true;
                            continue;
                        }
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(width, 58.0), Sense::click());
                        let colors = palette(ui.ctx());
                        profile_ui::nameplate(ui, rect, plate, response.hovered());
                        if prefs.profile.nameplate == plate {
                            ui.painter().rect_stroke(
                                rect,
                                10.0,
                                Stroke::new(1.4_f32, colors.accent),
                                egui::StrokeKind::Inside,
                            );
                        }
                        let content = profile_ui::nameplate_content(rect, plate);
                        let look = Profile {
                            nameplate: plate,
                            ..prefs.profile.clone()
                        };
                        let text_color = if plate == Nameplate::Default {
                            colors.subtext
                        } else {
                            Color32::from_rgb(221, 212, 209)
                        };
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
                                egui::Label::new(
                                    RichText::new(plate.label()).size(11.0).color(text_color),
                                )
                                .truncate()
                                .selectable(false),
                            );
                            profile_ui::plate_nick(
                                ui,
                                &look,
                                sample_nick(&prefs.nick),
                                "",
                                14.0,
                                Sense::hover(),
                            );
                        });
                        if response
                            .on_hover_text(if unlocked {
                                plate.label()
                            } else {
                                "Desbloqueie no Mercadinho"
                            })
                            .clicked()
                            && unlocked
                        {
                            prefs.profile.nameplate = plate;
                        }
                    }
                });
                if locked_plates {
                    ui.weak("Compre mais placas no Mercadinho.");
                }
            }),
            Tab::MiniProfile => section(ui, "Fundo do mini perfil", |ui| {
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
                ui.add_space(12.0);
                let colors = palette(ui.ctx());
                let [body, hero] = profile_ui::card_tints(&prefs.profile, &colors);
                egui::Frame::new()
                    .fill(body)
                    .corner_radius(12.0)
                    .inner_margin(12.0)
                    .stroke(Stroke::new(1.0_f32, colors.border))
                    .show(ui, |ui| {
                        let width = ui.available_width().min(288.0);
                        let (header, _) =
                            ui.allocate_exact_size(Vec2::new(width, 94.0), Sense::hover());
                        let banner = Rect::from_min_size(header.min, Vec2::new(width, 66.0));
                        ui.painter().rect_filled(banner, 9.0, hero);
                        if let Some(texture) = self.banner.texture(ui, prefs.banner.as_deref())
                            && let Some(size) = self.banner.current_size()
                        {
                            identity_art::cover(ui.painter(), banner, 9.0, texture, size, 0.5);
                        }
                        let portrait = Rect::from_min_size(
                            header.min + egui::vec2(9.0, 48.0),
                            Vec2::splat(42.0),
                        );
                        ui.painter().circle_filled(portrait.center(), 23.0, body);
                        let mut picture = ui.new_child(
                            egui::UiBuilder::new()
                                .id_salt("preview-portrait")
                                .max_rect(portrait),
                        );
                        avatar::show(
                            &mut picture,
                            prefs.avatar.as_deref(),
                            &mut self.avatar,
                            42.0,
                            prefs.profile.avatar_frame,
                            Sense::hover(),
                        );
                        profile_ui::nick(
                            ui,
                            &prefs.profile,
                            sample_nick(&prefs.nick),
                            "",
                            18.0,
                            Sense::hover(),
                        );
                        if !prefs.profile.pronouns.is_empty() {
                            ui.weak(&prefs.profile.pronouns);
                        }
                        if !prefs.profile.status.is_empty() {
                            ui.label(&prefs.profile.status);
                        }
                        if !prefs.profile.bio.is_empty() {
                            ui.label(&prefs.profile.bio);
                        }
                    });
            }),
            Tab::Badges => section(ui, "Badges no mini perfil", |ui| {
                let badges = &mut prefs.profile.hidden_badges;
                for (hidden, name) in [
                    (&mut badges.broadcast, "Transmissão"),
                    (&mut badges.watch, "Audiência"),
                    (&mut badges.owner, "Dono da sala"),
                    (&mut badges.creator, "Criador do Janjinha"),
                    (&mut badges.ambassador, "Embaixador"),
                    (&mut badges.pioneer, "Pioneiro"),
                    (&mut badges.age, "Tempo de Janjinha"),
                    (&mut badges.faction, "Facção"),
                    (&mut badges.multistream, "Multitelas"),
                    (&mut badges.regular, "Frequente em Salas"),
                    (&mut badges.night_owl, "Coruja"),
                    (&mut badges.lan, "Rede LAN"),
                    (&mut badges.challenges, "Desafios"),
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
                self.faction_quiz(ui, &mut prefs.profile);
                ui.separator();
                self.recognition(ui, prefs);
                ui.collapsing("Badge de criador", |ui| {
                    ui.add(
                        text(prefs.creator_code.get_or_insert_with(String::new))
                            .password(true)
                            .hint_text("Código privado de ativação")
                            .char_limit(64),
                    );
                });
            }),
        }
        image
    }

    fn faction_quiz(&mut self, ui: &mut egui::Ui, profile: &mut Profile) {
        ui.label(RichText::new("Descubra sua facção").strong());
        if !self.quiz_open {
            if let Some(faction) = profile.faction {
                ui.label(RichText::new(faction.label()).color(palette(ui.ctx()).accent));
                ui.weak(faction.detail());
            }
            if ui
                .button(if profile.faction.is_some() {
                    "Refazer questionário"
                } else {
                    "Responder questionário"
                })
                .clicked()
            {
                self.answers.clear();
                self.quiz_open = true;
            }
            return;
        }
        let step = self.answers.len();
        let (question, choices) = QUIZ[step];
        ui.label(format!("{}/{} · {question}", step + 1, QUIZ.len()));
        for offset in 0..4 {
            let index = (step + offset) % 4;
            if ui.button(choices[index]).clicked() {
                self.answers.push(Faction::ALL[index]);
                if self.answers.len() == QUIZ.len() {
                    profile.faction = Faction::from_answers(&self.answers);
                    profile.hidden_badges.faction = false;
                    profile.hide_badges = false;
                    self.quiz_open = false;
                }
                return;
            }
        }
        ui.horizontal(|ui| {
            if !self.answers.is_empty() && ui.button("Voltar uma pergunta").clicked() {
                self.answers.pop();
            }
            if ui.button("Cancelar questionário").clicked() {
                self.quiz_open = false;
            }
        });
    }

    fn recognition(&mut self, ui: &mut egui::Ui, prefs: &mut Preferences) {
        ui.collapsing("Embaixador e Pioneiro", |ui| {
            ui.weak("Envie o seu ID ao criador do Janjinha para receber um código de badge.");
            let id = prefs.badge_identity.as_ref().map(iroh::SecretKey::public);
            if let Some(id) = id {
                if ui.button("Copiar meu ID de badge").clicked() {
                    ui.ctx().copy_text(id.to_string());
                    self.badge_notice = Some((true, "ID copiado.".into()));
                }
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        text(&mut self.badge_code)
                            .hint_text("Código recebido")
                            .char_limit(96),
                    );
                    if ui.button("Ativar badge").clicked() {
                        self.badge_notice =
                            Some(match prefs.badge_grants.redeem(id, &self.badge_code) {
                                Some(role) => {
                                    self.badge_code.clear();
                                    match role {
                                        Role::Ambassador => {
                                            prefs.profile.hidden_badges.ambassador = false
                                        }
                                        Role::Pioneer => {
                                            prefs.profile.hidden_badges.pioneer = false
                                        }
                                    }
                                    prefs.profile.hide_badges = false;
                                    (
                                        true,
                                        format!(
                                            "{} ativado. Use Salvar para aplicar.",
                                            role.label()
                                        ),
                                    )
                                }
                                None => (
                                    false,
                                    "O código é inválido ou foi emitido para outro perfil.".into(),
                                ),
                            });
                    }
                });
                for role in Role::ALL {
                    if prefs.badge_grants.signature(role).is_some() {
                        ui.weak(format!("{} · ativado", role.label()));
                    }
                }
            }
            if let Some(secret) = prefs
                .creator_code
                .as_deref()
                .filter(|code| crate::profile::creator_secret(code).is_some())
            {
                ui.separator();
                ui.label(RichText::new("Emitir código de badge").strong());
                ui.add(
                    text(&mut self.recipient)
                        .hint_text("ID do perfil de quem vai receber")
                        .char_limit(100),
                );
                ui.horizontal_wrapped(|ui| {
                    for role in Role::ALL {
                        if ui.button(role.label()).clicked() {
                            let code = self
                                .recipient
                                .trim()
                                .parse::<iroh::PublicKey>()
                                .ok()
                                .and_then(|id| Grants::issue(secret, id, role));
                            self.badge_notice = Some(if let Some(code) = code {
                                ui.ctx().copy_text(code);
                                (true, "Código copiado. Envie-o ao perfil indicado.".into())
                            } else {
                                (false, "Confira o ID do perfil.".into())
                            });
                        }
                    }
                });
            }
            if let Some((ok, text)) = &self.badge_notice {
                if *ok {
                    ui.label(text);
                } else {
                    ui.colored_label(ui.visuals().error_fg_color, text);
                }
            }
        });
    }

    fn colors(
        &mut self,
        ui: &mut egui::Ui,
        current: &mut Option<[u8; 3]>,
        wallet: &super::economy::Wallet,
    ) {
        use super::economy::{COLORS, Item};
        ui.label(RichText::new("Cor do nick").strong());
        let mut locked_colors = false;
        ui.horizontal_wrapped(|ui| {
            if ui.selectable_label(current.is_none(), "Tema").clicked() {
                *current = None;
                self.hex.clear();
            }
            for (color, label) in COLORS {
                let unlocked = wallet.allows_color(color);
                if !unlocked && *current != Some(color) {
                    locked_colors = true;
                    continue;
                }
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
                if response
                    .on_hover_text(if unlocked {
                        label
                    } else {
                        "Desbloqueie no Mercadinho"
                    })
                    .clicked()
                    && unlocked
                {
                    *current = Some(color);
                    self.hex = format_hex(color);
                }
            }
        });
        if !wallet.owns(Item::CustomColor) {
            if locked_colors {
                ui.weak("Compre mais cores ou Cor HEX personalizada no Mercadinho.");
            } else {
                ui.weak("Desbloqueie Cor HEX personalizada no Mercadinho.");
            }
            return;
        }
        ui.horizontal(|ui| {
            let default = palette(ui.ctx()).text.to_array();
            let mut color = current.unwrap_or([default[0], default[1], default[2]]);
            if ui.color_edit_button_srgb(&mut color).changed() {
                *current = Some(color);
                self.hex = format_hex(color);
            }
            if ui
                .add(
                    text(&mut self.hex)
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
    unlocked: bool,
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
    if unlocked {
        response.clicked()
    } else {
        response.on_hover_text("Desbloqueie no Mercadinho");
        false
    }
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
