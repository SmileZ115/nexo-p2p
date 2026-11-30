use eframe::egui::{self, RichText, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::{
    integrity,
    profile::{AvatarFrame, BadgeLevels, Nameplate, NickEffect, NickFont, Profile},
};

use super::{
    Desktop,
    activity::Totals,
    avatar, profile_ui,
    style::{Icon, icon, palette},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Item {
    Frame(AvatarFrame),
    Font(NickFont),
    Effect(NickEffect),
    Color([u8; 3]),
    CustomColor,
    Plate(Nameplate),
}

pub(super) const COLORS: [([u8; 3], &str); 10] = [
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
impl Item {
    pub fn color(value: [u8; 3]) -> Self {
        if COLORS.iter().any(|&(color, _)| color == value) {
            Self::Color(value)
        } else {
            Self::CustomColor
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Frame(frame) => frame.label(),
            Self::Font(font) => font.label(),
            Self::Effect(effect) => effect.label(),
            Self::Color(value) => COLORS
                .iter()
                .find(|entry| entry.0 == value)
                .map_or("Cor", |entry| entry.1),
            Self::CustomColor => "Cor HEX personalizada",
            Self::Plate(plate) => plate.label(),
        }
    }

    fn price(self) -> u32 {
        match self {
            Self::Frame(AvatarFrame::Default)
            | Self::Font(NickFont::Default)
            | Self::Effect(NickEffect::Default)
            | Self::Plate(Nameplate::Default) => 0,
            Self::Frame(AvatarFrame::Copper)
            | Self::Font(NickFont::Pixel)
            | Self::Effect(NickEffect::Gradient)
            | Self::Plate(Nameplate::Aurora) => 30,
            Self::Color(_) => 20,
            Self::CustomColor => 60,
            Self::Font(_) | Self::Effect(_) => 65,
            Self::Frame(_) | Self::Plate(_) => 85,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ChallengeUnit {
    Count,
    Seconds,
}

#[derive(Clone, Copy)]
pub(super) struct Challenge {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub target: u64,
    pub unit: ChallengeUnit,
    pub coins: u32,
    pub progress: fn(&Totals) -> u64,
}

const CHALLENGES: [Challenge; 12] = [
    Challenge {
        key: "report",
        name: "Caça-Bugs",
        description: "Envie um relato de diagnóstico aceito pelo GitHub.",
        target: 1,
        unit: ChallengeUnit::Count,
        coins: 65,
        progress: |t| u64::from(t.reported),
    },
    Challenge {
        key: "first-stream",
        name: "Primeira Transmissão",
        description: "Inicie e conclua uma transmissão na sala.",
        target: 1,
        unit: ChallengeUnit::Count,
        coins: 45,
        progress: |t| u64::from(t.completed_streams() >= 1),
    },
    Challenge {
        key: "marathon",
        name: "Maratona em Call",
        description: "Assista por 30 minutos em uma sala com mais alguém.",
        target: 1800,
        unit: ChallengeUnit::Seconds,
        coins: 60,
        progress: |t| t.call.as_secs(),
    },
    Challenge {
        key: "grid",
        name: "Diretor de Grade",
        description: "Mantenha duas transmissões simultâneas por 5 minutos.",
        target: 300,
        unit: ChallengeUnit::Seconds,
        coins: 70,
        progress: |t| t.multistream.as_secs(),
    },
    Challenge {
        key: "host",
        name: "Anfitrião da Casa",
        description: "Receba uma visita na sua sala ou reabra uma sala recente.",
        target: 1,
        unit: ChallengeUnit::Count,
        coins: 50,
        progress: |t| u64::from(t.hosted || t.reopened),
    },
    Challenge {
        key: "lan",
        name: "Modo LAN / Diagnóstico",
        description: "Use uma sala em LAN ou gere um relatório de diagnóstico.",
        target: 1,
        unit: ChallengeUnit::Count,
        coins: 30,
        progress: |t| u64::from(t.lan || t.diagnostic),
    },
    Challenge {
        key: "visits-5",
        name: "Explorador de Salas",
        description: "Entre em 5 salas no total.",
        target: 5,
        unit: ChallengeUnit::Count,
        coins: 35,
        progress: |t| u64::from(t.visits),
    },
    Challenge {
        key: "visits-25",
        name: "Veterano de Salas",
        description: "Entre em 25 salas no total.",
        target: 25,
        unit: ChallengeUnit::Count,
        coins: 75,
        progress: |t| u64::from(t.visits),
    },
    Challenge {
        key: "broadcast-1h",
        name: "No Ar por 1 Hora",
        description: "Transmita por 1 hora acumulada com espectadores.",
        target: 3600,
        unit: ChallengeUnit::Seconds,
        coins: 80,
        progress: |t| t.broadcast.as_secs(),
    },
    Challenge {
        key: "watch-3h",
        name: "Cinéfilo da Call",
        description: "Assista a transmissões por 3 horas acumuladas.",
        target: 3 * 3600,
        unit: ChallengeUnit::Seconds,
        coins: 85,
        progress: |t| t.watch.as_secs(),
    },
    Challenge {
        key: "night-owl-challenge",
        name: "Madrugada na Sala",
        description: "Fique 30 minutos em salas entre meia-noite e 6 h.",
        target: 1800,
        unit: ChallengeUnit::Seconds,
        coins: 60,
        progress: |t| t.overnight.as_secs(),
    },
    Challenge {
        key: "streams-5",
        name: "Produtor Frequente",
        description: "Conclua 5 transmissões em salas.",
        target: 5,
        unit: ChallengeUnit::Count,
        coins: 70,
        progress: |t| u64::from(t.completed_streams()),
    },
];

const DAILY_CHALLENGES: [Challenge; 3] = [
    Challenge {
        key: "visit",
        name: "Presença Diária",
        description: "Entre em uma sala hoje.",
        target: 1,
        unit: ChallengeUnit::Count,
        coins: 15,
        progress: |t| u64::from(t.daily.visits),
    },
    Challenge {
        key: "watch-15m",
        name: "Sessão do Dia",
        description: "Assista a transmissões por 15 minutos hoje.",
        target: 900,
        unit: ChallengeUnit::Seconds,
        coins: 20,
        progress: |t| t.daily.watch.as_secs(),
    },
    Challenge {
        key: "broadcast-10m",
        name: "Transmissão do Dia",
        description: "Transmita por 10 minutos com espectadores hoje.",
        target: 600,
        unit: ChallengeUnit::Seconds,
        coins: 25,
        progress: |t| t.daily.broadcast.as_secs(),
    },
];

const WEEKLY_CHALLENGES: [Challenge; 3] = [
    Challenge {
        key: "visits-5",
        name: "Semana Movimentada",
        description: "Entre em 5 salas nesta semana.",
        target: 5,
        unit: ChallengeUnit::Count,
        coins: 35,
        progress: |t| u64::from(t.weekly.visits),
    },
    Challenge {
        key: "watch-2h",
        name: "Maratona da Semana",
        description: "Assista a transmissões por 2 horas nesta semana.",
        target: 2 * 3600,
        unit: ChallengeUnit::Seconds,
        coins: 55,
        progress: |t| t.weekly.watch.as_secs(),
    },
    Challenge {
        key: "broadcast-1h",
        name: "Estúdio da Semana",
        description: "Transmita por 1 hora com espectadores nesta semana.",
        target: 3600,
        unit: ChallengeUnit::Seconds,
        coins: 65,
        progress: |t| t.weekly.broadcast.as_secs(),
    },
];

fn daily_grant_key(day_key: &str, key: &str) -> String {
    format!("daily:{day_key}:{key}")
}

fn weekly_grant_key(week_key: &str, key: &str) -> String {
    format!("weekly:{week_key}:{key}")
}

fn is_challenge_grant(grant: &str) -> bool {
    grant.starts_with("daily:")
        || grant.starts_with("weekly:")
        || CHALLENGES.iter().any(|challenge| challenge.key == grant)
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Wallet {
    balance: u32,
    unlocked: Vec<Item>,
    granted: BTreeSet<String>,
}

impl Default for Wallet {
    fn default() -> Self {
        Self {
            balance: 145,
            unlocked: Vec::new(),
            granted: BTreeSet::new(),
        }
    }
}

impl Wallet {
    const FILE: &str = "mercadinho.json";

    pub fn load() -> Self {
        integrity::load(Self::FILE).unwrap_or_default()
    }

    pub fn owns(&self, item: Item) -> bool {
        item.price() == 0 || self.unlocked.contains(&item)
    }

    pub fn allows(&self, profile: &Profile) -> bool {
        [
            Item::Frame(profile.avatar_frame),
            Item::Font(profile.font),
            Item::Effect(profile.effect),
            Item::Plate(profile.nameplate),
        ]
        .into_iter()
        .all(|item| self.owns(item))
            && profile.color.is_none_or(|color| self.allows_color(color))
            && (profile.prism_colors.is_none() || self.owns(Item::CustomColor))
    }

    pub fn allows_color(&self, color: [u8; 3]) -> bool {
        self.owns(Item::CustomColor) || self.owns(Item::color(color))
    }

    fn buy(&mut self, item: Item) -> anyhow::Result<()> {
        *self = integrity::update(Self::FILE, |wallet: &mut Self| {
            if wallet.owns(item) {
                return Ok(false);
            }
            wallet.balance = wallet
                .balance
                .checked_sub(item.price())
                .ok_or_else(|| std::io::Error::other("Saldo insuficiente."))?;
            wallet.unlocked.push(item);
            Ok(true)
        })?;
        Ok(())
    }

    pub fn reward(&mut self, totals: &Totals, badges: BadgeLevels) -> std::io::Result<()> {
        let mut candidate = self.clone();
        candidate.apply_rewards(totals, badges);
        if candidate.granted == self.granted {
            return Ok(());
        }
        *self = integrity::update(Self::FILE, |wallet: &mut Self| {
            let previous = wallet.granted.len();
            wallet.apply_rewards(totals, badges);
            Ok(previous != wallet.granted.len())
        })?;
        Ok(())
    }

    pub fn completed_challenges(&self) -> u32 {
        self.granted
            .iter()
            .filter(|grant| is_challenge_grant(grant))
            .count() as u32
    }

    fn apply_rewards(&mut self, totals: &Totals, badges: BadgeLevels) {
        for challenge in CHALLENGES {
            if (challenge.progress)(totals) >= challenge.target
                && self.granted.insert(challenge.key.into())
            {
                self.balance = self.balance.saturating_add(challenge.coins);
            }
        }
        if !totals.daily.key.is_empty() {
            for challenge in DAILY_CHALLENGES {
                if (challenge.progress)(totals) >= challenge.target
                    && self
                        .granted
                        .insert(daily_grant_key(&totals.daily.key, challenge.key))
                {
                    self.balance = self.balance.saturating_add(challenge.coins);
                }
            }
        }
        if !totals.weekly.key.is_empty() {
            for challenge in WEEKLY_CHALLENGES {
                if (challenge.progress)(totals) >= challenge.target
                    && self
                        .granted
                        .insert(weekly_grant_key(&totals.weekly.key, challenge.key))
                {
                    self.balance = self.balance.saturating_add(challenge.coins);
                }
            }
        }
        for (name, level) in [("broadcast", badges.broadcast), ("watch", badges.watch)] {
            for rank in 1..=level {
                if self.granted.insert(format!("{name}-{rank}")) {
                    self.balance = self.balance.saturating_add(15 + u32::from(rank) * 5);
                }
            }
        }
        for (key, active) in [
            ("multistream", badges.multistream),
            ("regular", badges.regular),
            ("night-owl", badges.night_owl),
            ("lan-badge", badges.lan),
        ] {
            if active && self.granted.insert(key.into()) {
                self.balance = self.balance.saturating_add(25);
            }
        }
    }
}

const TABS: [&str; 7] = [
    "Molduras",
    "Fontes",
    "Efeitos de fonte",
    "Cores",
    "Placas de identificação",
    "Como funciona",
    "Desafios",
];

#[derive(Default)]
pub(super) struct Shop {
    pub open: bool,
    tab: usize,
    error: Option<String>,
    portrait: avatar::ImageCache,
}

impl Desktop {
    pub(super) fn shop_actions(&mut self, ui: &mut egui::Ui) {
        if icon(ui, Icon::Shop, "Abrir mercadinho", self.shop.open).clicked() {
            self.shop.open = !self.shop.open;
        }
        let label = format!("{} moedas", self.wallet.balance);
        let value = self.wallet.balance.to_string();
        let font = egui::FontId::proportional(14.0);
        let colors = palette(ui.ctx());
        let text = ui.painter().layout_no_wrap(value, font, colors.text);
        let size = Vec2::new(text.size().x + 35.0, 28.0);
        let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect_filled(rect, 8.0, colors.crust);
        let coin = egui::Rect::from_center_size(
            rect.left_center() + Vec2::new(13.0, 0.0),
            Vec2::splat(16.0),
        );
        super::icons::paint_coin(ui, coin);
        ui.painter().galley(
            rect.left_center() + Vec2::new(25.0, -text.size().y / 2.0),
            text,
            colors.text,
        );
        response.on_hover_text(label);
    }

    pub(super) fn shop_window(&mut self, ctx: &egui::Context) {
        if !self.shop.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Mercadinho")
            .open(&mut open)
            .collapsible(false)
            .default_width(520.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let (coin, _) = ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::hover());
                    super::icons::paint_coin(ui, coin);
                    ui.heading(format!("{} moedas", self.wallet.balance));
                });
                ui.horizontal_wrapped(|ui| {
                    for (index, title) in TABS.iter().enumerate() {
                        ui.selectable_value(&mut self.shop.tab, index, *title);
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().max_height((ctx.screen_rect().height() - 155.0).max(200.0)).show(ui, |ui| {
                    match self.shop.tab {
                        5 => {
                            ui.label("Você começa com 145 moedas. Use-as para desbloquear molduras, fontes, efeitos, cores e placas.");
                            ui.label("Desafios diários, semanais, permanentes e novos níveis de badges dão moedas automaticamente.");
                            ui.label("Concluir desafios também aumenta o nível da sua badge de Desafios no mini perfil.");
                            ui.label("Depois de comprar, escolha o item em Configurações → Perfil. O saldo e os desbloqueios ficam neste dispositivo.");
                        }
                        6 => self.shop_challenges(ui),
                        tab => self.shop_catalog(ui, tab),
                    }
                });
                if let Some(message) = &self.shop.error {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
            });
        self.shop.open = open;
    }

    fn shop_challenges(&self, ui: &mut egui::Ui) {
        let totals = self.activity.totals();
        let done = self.wallet.completed_challenges();
        let noun = if done == 1 {
            "desafio concluído"
        } else {
            "desafios concluídos"
        };
        ui.weak(format!("{done} {noun} no total"));
        ui.add_space(6.0);

        ui.strong("Desafios diários");
        ui.weak("Renovam todo dia.");
        ui.add_space(3.0);
        for challenge in DAILY_CHALLENGES {
            let complete = !totals.daily.key.is_empty()
                && self
                    .wallet
                    .granted
                    .contains(&daily_grant_key(&totals.daily.key, challenge.key));
            self.challenge_card(ui, challenge, totals, complete);
        }

        ui.add_space(6.0);
        ui.strong("Desafios semanais");
        ui.weak("Renovam toda semana.");
        ui.add_space(3.0);
        for challenge in WEEKLY_CHALLENGES {
            let complete = !totals.weekly.key.is_empty()
                && self
                    .wallet
                    .granted
                    .contains(&weekly_grant_key(&totals.weekly.key, challenge.key));
            self.challenge_card(ui, challenge, totals, complete);
        }

        ui.add_space(6.0);
        ui.strong("Desafios permanentes");
        ui.add_space(3.0);
        for challenge in CHALLENGES {
            let complete = self.wallet.granted.contains(challenge.key);
            self.challenge_card(ui, challenge, totals, complete);
        }
    }

    fn challenge_card(
        &self,
        ui: &mut egui::Ui,
        challenge: Challenge,
        totals: &Totals,
        complete: bool,
    ) {
        let progress = (challenge.progress)(totals).min(challenge.target);
        ui.group(|ui| {
            ui.strong(challenge.name);
            ui.label(challenge.description);
            let step = match challenge.unit {
                ChallengeUnit::Count => format!("{progress}/{}", challenge.target),
                ChallengeUnit::Seconds => format!(
                    "{} / {}",
                    format_clock(progress),
                    format_clock(challenge.target)
                ),
            };
            ui.add(egui::ProgressBar::new(progress as f32 / challenge.target as f32).text(step));
            ui.label(if complete {
                format!("+{} moedas recebidas", challenge.coins)
            } else {
                format!("Recompensa · {} moedas", challenge.coins)
            });
        });
        ui.add_space(5.0);
    }

    fn shop_catalog(&mut self, ui: &mut egui::Ui, tab: usize) {
        let items: Vec<Item> = match tab {
            0 => AvatarFrame::ALL.iter().copied().map(Item::Frame).collect(),
            1 => NickFont::ALL.iter().copied().map(Item::Font).collect(),
            2 => NickEffect::ALL.iter().copied().map(Item::Effect).collect(),
            3 => COLORS
                .into_iter()
                .map(|(value, _)| Item::Color(value))
                .chain([Item::CustomColor])
                .collect(),
            4 => Nameplate::ALL.iter().copied().map(Item::Plate).collect(),
            _ => return,
        };
        for item in items {
            ui.horizontal(|ui| {
                match item {
                    Item::Frame(frame) => {
                        avatar::show(
                            ui,
                            self.preferences.avatar.as_deref(),
                            &mut self.shop.portrait,
                            33.0,
                            frame,
                            egui::Sense::hover(),
                        );
                    }
                    Item::Plate(plate) => {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::new(84.0, 29.0), egui::Sense::hover());
                        profile_ui::nameplate(ui, rect, plate, false);
                    }
                    Item::Font(_) | Item::Effect(_) => {
                        let mut profile = Profile::default();
                        match item {
                            Item::Font(value) => profile.font = value,
                            Item::Effect(value) => profile.effect = value,
                            _ => {}
                        }
                        profile_ui::nick(ui, &profile, "Aa", "", 19.0, egui::Sense::hover());
                    }
                    Item::Color([r, g, b]) => {
                        let (rect, _) =
                            ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::hover());
                        ui.painter()
                            .rect_filled(rect, 5.0, egui::Color32::from_rgb(r, g, b));
                    }
                    Item::CustomColor => {}
                }
                ui.label(item.label());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.wallet.owns(item) {
                        ui.label(
                            RichText::new(if item.price() == 0 {
                                "Grátis"
                            } else {
                                "Desbloqueado"
                            })
                            .color(palette(ui.ctx()).accent),
                        );
                    } else if ui
                        .add_enabled(
                            self.wallet.balance >= item.price(),
                            egui::Button::new(format!("Comprar · {}", item.price())),
                        )
                        .clicked()
                    {
                        self.shop.error =
                            self.wallet.buy(item).err().map(|error| error.to_string());
                    }
                });
            });
            ui.separator();
        }
    }
}

fn format_clock(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_setup_is_affordable_and_rewards_are_idempotent() {
        let mut wallet = Wallet::default();
        let starter = [
            Item::Frame(AvatarFrame::Copper),
            Item::Font(NickFont::Pixel),
            Item::Effect(NickEffect::Gradient),
            Item::Color(COLORS[0].0),
            Item::Plate(Nameplate::Aurora),
        ];
        assert!(starter.iter().map(|item| item.price()).sum::<u32>() <= wallet.balance);
        assert!(starter.iter().all(|&item| !wallet.owns(item)));
        let totals = Totals {
            reported: true,
            ..Totals::default()
        };
        let badges = BadgeLevels::from_seconds(1800, 0);
        wallet.apply_rewards(&totals, badges);
        assert_eq!(wallet.balance, 145 + 65 + 20);
        let mut reopened: Wallet =
            serde_json::from_slice(&serde_json::to_vec(&wallet).unwrap()).unwrap();
        reopened.apply_rewards(&totals, badges);
        assert_eq!(reopened.balance, wallet.balance);
    }
}
