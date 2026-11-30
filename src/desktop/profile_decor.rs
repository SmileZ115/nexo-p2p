use std::f32::consts::TAU;

use eframe::egui::{
    self, Align, Color32, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2,
    epaint::CubicBezierShape,
};

use crate::profile::{AGE_LABELS, AvatarFrame, BadgeLevels, Faction};

use super::{profile_motion, profile_ui::mix, style::palette};
pub(super) use profile_motion::face_outline;

pub(super) fn rgb(red: u8, green: u8, blue: u8) -> Color32 {
    Color32::from_rgb(red, green, blue)
}

fn light(color: Color32, amount: f32) -> Color32 {
    mix(color, Color32::WHITE, amount)
}

fn dark(color: Color32, amount: f32) -> Color32 {
    mix(color, rgb(13, 13, 28), amount)
}

pub(super) fn poly(p: &Painter, points: &[Pos2], color: Color32) {
    p.add(Shape::convex_polygon(points.to_vec(), color, Stroke::NONE));
}

pub(super) fn line(p: &Painter, points: [Pos2; 2], width: f32, color: Color32) {
    p.line_segment(points, Stroke::new(width, color));
}

pub(super) fn curve(p: &Painter, points: [Pos2; 4], width: f32, color: Color32) {
    p.add(CubicBezierShape::from_points_stroke(
        points,
        false,
        Color32::TRANSPARENT,
        Stroke::new(width, color),
    ));
}

pub(super) fn diamond(p: &Painter, center: Pos2, radius: f32, color: Color32) {
    poly(
        p,
        &[
            center + Vec2::new(0.0, -radius * 1.18),
            center + Vec2::new(radius * 0.72, 0.0),
            center + Vec2::new(0.0, radius * 1.18),
            center + Vec2::new(-radius * 0.72, 0.0),
        ],
        color,
    );
}

pub(super) fn shine(p: &Painter, xy: Pos2, size: f32, color: Color32) {
    line(
        p,
        [xy - Vec2::Y * size, xy + Vec2::Y * size],
        (size / 2.8).max(0.6),
        color,
    );
    line(
        p,
        [xy - Vec2::X * size * 0.66, xy + Vec2::X * size * 0.66],
        (size / 2.8).max(0.6),
        color,
    );
}

pub(super) fn avatar_frame(ui: &egui::Ui, rect: Rect, frame: AvatarFrame) {
    let p = ui.painter();
    let (primary, secondary) = match frame {
        AvatarFrame::Default => {
            p.circle_stroke(
                rect.center(),
                rect.width() * 0.5 - 0.8,
                Stroke::new(1.4_f32, palette(ui.ctx()).border),
            );
            return;
        }
        AvatarFrame::Copper => (rgb(252, 190, 117), rgb(188, 94, 102)),
        AvatarFrame::Crystal => (rgb(160, 250, 255), rgb(114, 128, 246)),
        AvatarFrame::Prism => (rgb(244, 132, 213), rgb(112, 222, 255)),
        _ => {
            profile_motion::frame(ui, rect, frame);
            return;
        }
    };
    let center = rect.center();
    let r = rect.width() * 0.5 - 2.1;
    let k = (r / 21.0).clamp(0.69, 1.28);
    p.circle_stroke(center, r, Stroke::new(4.0 * k, dark(secondary, 0.59)));
    let point = |fraction: f32, radius: f32| center + Vec2::angled(fraction * TAU) * radius;
    let phase = if frame == AvatarFrame::Prism {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(24));
        ui.input(|input| input.time as f32 * 0.13)
    } else {
        0.0
    };
    let colors = |step: f32| mix(primary, secondary, ((step + phase) * TAU).sin() * 0.5 + 0.5);
    for i in 0..52 {
        let step = i as f32 / 52.0;
        line(
            p,
            [point(step, r), point(step + 1.0 / 52.0, r)],
            2.05 * k,
            colors(step),
        );
    }
    p.circle_stroke(
        center,
        r - 1.9 * k,
        Stroke::new(0.72 * k, light(primary, 0.45).gamma_multiply(0.70)),
    );
    match frame {
        AvatarFrame::Copper => {
            for side in [0.39_f32, 0.89] {
                for offset in [-0.055_f32, 0.0, 0.055] {
                    let angle = side + offset;
                    let outer = point(angle - 0.045, r + 3.1 * k);
                    let root = point(angle + 0.036, r - 1.35 * k);
                    let stem = point(angle, r);
                    poly(
                        p,
                        &[outer, stem, root, point(angle - 0.012, r + 1.6 * k)],
                        light(primary, (offset + 0.055) * 3.4),
                    );
                    line(p, [root, outer], 0.67 * k, dark(secondary, 0.2));
                }
                diamond(p, point(side, r), 2.7 * k, rgb(255, 227, 168));
            }
        }
        AvatarFrame::Crystal => {
            for side in [0.37_f32, 0.87] {
                for (offset, size) in [(-0.060_f32, 2.65_f32), (0.0, 4.4), (0.060, 2.65)] {
                    let tip = point(side + offset, r + 0.15 * k);
                    let normal = (tip - center).normalized();
                    let tangent = Vec2::new(-normal.y, normal.x);
                    let width = size * 0.62 * k;
                    let bottom = tip - normal * (size * 0.73 * k);
                    let top = tip + normal * (size * 0.65 * k);
                    poly(
                        p,
                        &[top, tip + tangent * width, bottom, tip - tangent * width],
                        dark(secondary, 0.27),
                    );
                    poly(
                        p,
                        &[top, tip + tangent * width, bottom, tip],
                        colors(side + offset),
                    );
                    poly(p, &[top, tip, tip - tangent * width], light(primary, 0.44));
                }
            }
        }
        AvatarFrame::Prism => {
            for side in [0.125_f32, 0.625] {
                let ribbon = [
                    point(side - 0.18, r - k),
                    point(side - 0.14, r + 5.0 * k),
                    point(side + 0.045, r + 4.0 * k),
                    point(side + 0.11, r - 0.4 * k),
                ];
                curve(p, ribbon, 3.2 * k, dark(colors(side), 0.12));
                curve(p, ribbon, 1.1 * k, light(colors(side), 0.32));
                shine(
                    p,
                    point(side + 0.025, r + 2.25 * k),
                    3.3 * k,
                    light(colors(side), 0.68),
                );
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy)]
enum Crest {
    Studio,
    Audience,
    Host,
    Creator,
    Ambassador,
    Pioneer,
    Age,
    Multistream,
    Regular,
    NightOwl,
    Lan,
    Challenges,
    Faction(Faction),
}

pub(super) struct SpecialBadges {
    pub owner: bool,
    pub creator: bool,
    pub ambassador: bool,
    pub pioneer: bool,
    pub age: Option<u8>,
    pub faction: Option<Faction>,
}

pub(super) fn badges(ui: &mut egui::Ui, badges: BadgeLevels, special: SpecialBadges) {
    if special.creator {
        badge(
            ui,
            Crest::Creator,
            "Criador do Janjinha",
            "Desenvolvimento do aplicativo".into(),
            rgb(235, 152, 255),
            None,
        );
    }
    if special.owner {
        badge(
            ui,
            Crest::Host,
            "Dono da sala",
            "Anfitrião desta sala".into(),
            rgb(255, 190, 104),
            None,
        );
    }
    for (shown, mark, title, detail, color) in [
        (
            special.ambassador,
            Crest::Ambassador,
            "Embaixador",
            "Ajuda a comunidade a crescer",
            rgb(127, 221, 255),
        ),
        (
            special.pioneer,
            Crest::Pioneer,
            "Pioneiro",
            "Acompanhou o desenvolvimento desde o início",
            rgb(255, 182, 107),
        ),
    ] {
        if shown {
            badge(ui, mark, title, detail.into(), color, None);
        }
    }
    if let Some(age) = special.age
        && let Some(label) = age
            .checked_sub(1)
            .and_then(|index| AGE_LABELS.get(usize::from(index)))
    {
        badge(
            ui,
            Crest::Age,
            "Tempo de Janjinha",
            (*label).into(),
            rgb(172, 172, 255),
            Some(age),
        );
    }
    if let Some(faction) = special.faction {
        let color = match faction {
            Faction::Aurora => rgb(242, 147, 255),
            Faction::Forge => rgb(255, 133, 102),
            Faction::Tide => rgb(115, 219, 255),
            Faction::Grove => rgb(144, 235, 153),
        };
        badge(
            ui,
            Crest::Faction(faction),
            faction.label(),
            faction.detail().into(),
            color,
            None,
        );
    }
    for (active, crest, label, detail, color) in [
        (
            badges.multistream,
            Crest::Multistream,
            "Multitelas",
            "5 min com duas ou mais transmissões",
            rgb(156, 161, 255),
        ),
        (
            badges.regular,
            Crest::Regular,
            "Frequente em Salas",
            "10 visitas a salas",
            rgb(113, 224, 171),
        ),
        (
            badges.night_owl,
            Crest::NightOwl,
            "Coruja",
            "30 min em salas entre meia-noite e 6 h",
            rgb(237, 164, 255),
        ),
        (
            badges.lan,
            Crest::Lan,
            "Rede LAN",
            "Sala usada em modo LAN",
            rgb(119, 214, 240),
        ),
    ] {
        if active {
            badge(ui, crest, label, detail.into(), color, None);
        }
    }
    for (level, seconds, crest, label) in [
        (
            badges.broadcast,
            badges.broadcast_seconds,
            Crest::Studio,
            "Transmissão",
        ),
        (
            badges.watch,
            badges.watch_seconds,
            Crest::Audience,
            "Audiência",
        ),
    ] {
        let Some(index) = level.checked_sub(1).map(usize::from) else {
            continue;
        };
        let detail = if seconds == 0 {
            "Tempo acumulado indisponível nesta versão".into()
        } else {
            let next = BadgeLevels::THRESHOLDS.get(usize::from(level)).map_or_else(
                || "Nível máximo".to_owned(),
                |&threshold| format!("Próximo nível em {}", duration_label(threshold)),
            );
            format!("{} acumulados · {next}", duration_label(seconds))
        };
        let color = [
            rgb(232, 157, 130),
            rgb(171, 211, 244),
            rgb(255, 198, 87),
            rgb(126, 239, 221),
        ][index.min(3)];
        badge(ui, crest, label, detail, color, Some(level));
    }
    if badges.challenges_completed > 0 {
        let count = badges.challenges_completed;
        let level = BadgeLevels::challenge_level(count);
        let index = usize::from(level.saturating_sub(1));
        let next = BadgeLevels::CHALLENGE_THRESHOLDS
            .get(usize::from(level))
            .map_or_else(
                || "Nível máximo".to_owned(),
                |&threshold| format!("Próximo nível em {threshold}"),
            );
        let noun = if count == 1 {
            "desafio concluído"
        } else {
            "desafios concluídos"
        };
        let detail = format!("{count} {noun} · {next}");
        let color = [
            rgb(232, 157, 130),
            rgb(171, 211, 244),
            rgb(255, 198, 87),
            rgb(126, 239, 221),
        ][index.min(3)];
        badge(ui, Crest::Challenges, "Desafios", detail, color, Some(level));
    }
}

fn duration_label(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours} h {minutes:02} min {seconds:02} s")
    } else {
        format!("{minutes} min {seconds:02} s")
    }
}

fn badge(
    ui: &mut egui::Ui,
    mark: Crest,
    name: &str,
    detail: String,
    color: Color32,
    level: Option<u8>,
) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(34.0), Sense::hover());
    crest(ui.painter(), rect, mark, color, level);
    if response.contains_pointer() {
        egui::Area::new(response.id.with("badge-preview"))
            .order(egui::Order::Tooltip)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(rect.center_top() - Vec2::new(0.0, 6.0))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(172.0);
                    ui.with_layout(egui::Layout::top_down(Align::Center), |ui| {
                        ui.add_space(6.0);
                        let (rect, _) = ui.allocate_exact_size(Vec2::splat(68.0), Sense::hover());
                        crest(ui.painter(), rect, mark, color, level);
                        ui.add(
                            egui::Label::new(RichText::new(name).size(16.0).strong())
                                .selectable(false),
                        );
                        if let Some(level) = level {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("Nível {level}"))
                                        .color(color)
                                        .size(11.5),
                                )
                                .selectable(false),
                            );
                        }
                        ui.add(egui::Label::new(RichText::new(detail).weak()).selectable(false));
                        ui.add_space(6.0);
                    });
                });
            });
    }
}

fn crest(p: &Painter, rect: Rect, mark: Crest, color: Color32, level: Option<u8>) {
    let k = rect.width() / 40.0;
    let at = |x, y| rect.left_top() + Vec2::new(x, y) * k;
    let bright = light(color, 0.58);
    let shade = dark(color, 0.55);
    let ink = rgb(30, 24, 49);
    let shield = [
        at(20.0, 2.0),
        at(34.5, 8.0),
        at(37.0, 20.5),
        at(32.5, 29.0),
        at(20.0, 37.0),
        at(7.5, 29.0),
        at(3.0, 20.5),
        at(5.5, 8.0),
    ];
    p.circle_filled(at(20.0, 18.8), 18.5 * k, color.gamma_multiply(0.18));
    p.add(Shape::convex_polygon(
        shield.to_vec(),
        dark(color, 0.73),
        Stroke::new(1.35 * k, color),
    ));
    poly(
        p,
        &[
            at(20.0, 4.8),
            at(7.8, 10.2),
            at(5.8, 20.0),
            at(20.0, 16.1),
            at(34.1, 20.0),
            at(32.2, 10.2),
        ],
        shade,
    );
    line(p, [at(10.5, 9.0), at(20.0, 5.0)], 1.0 * k, bright);
    line(
        p,
        [at(20.0, 5.0), at(29.5, 9.0)],
        1.0 * k,
        color.gamma_multiply(0.82),
    );

    match mark {
        Crest::Studio => {
            // A camera body with a contrasting play triangle and colored side lens.
            poly(
                p,
                &[
                    at(27.0, 17.0),
                    at(33.0, 14.0),
                    at(33.0, 24.4),
                    at(27.0, 21.8),
                ],
                color,
            );
            p.rect_filled(
                Rect::from_min_max(at(8.7, 12.8), at(27.8, 25.7)),
                3.6 * k,
                bright,
            );
            p.rect_filled(
                Rect::from_min_max(at(10.0, 14.0), at(26.6, 22.8)),
                2.6 * k,
                color,
            );
            poly(p, &[at(16.3, 15.4), at(16.3, 23.5), at(23.0, 19.45)], ink);
            p.circle_filled(at(27.5, 11.0), 1.8 * k, rgb(255, 111, 140));
        }
        Crest::Audience => {
            // Tessellate the almond from two mirrored curves so it stays recognizable at 1x scale.
            let eye: Vec<_> = (0..=16)
                .map(|i| {
                    let f = i as f32 * TAU / 16.0;
                    at(20.0 + 12.0 * f.cos(), 19.0 + 6.5 * f.sin() * f.sin().abs())
                })
                .collect();
            poly(p, &eye, bright);
            p.circle_filled(at(20.0, 19.0), 5.3 * k, shade);
            p.circle_filled(at(20.0, 19.0), 2.7 * k, ink);
            p.circle_filled(at(18.8, 17.5), 1.25 * k, Color32::WHITE);
            line(p, [at(17.8, 9.8), at(20.0, 8.2)], 0.9 * k, color);
            line(p, [at(20.0, 8.2), at(22.2, 9.8)], 0.9 * k, color);
        }
        Crest::Host => {
            poly(
                p,
                &[
                    at(10.0, 18.0),
                    at(30.0, 18.0),
                    at(27.7, 25.3),
                    at(12.3, 25.3),
                ],
                color,
            );
            poly(p, &[at(9.0, 14.5), at(15.2, 18.2), at(10.6, 20.2)], color);
            poly(p, &[at(31.0, 14.5), at(24.8, 18.2), at(29.4, 20.2)], color);
            poly(
                p,
                &[
                    at(15.2, 18.0),
                    at(20.0, 11.0),
                    at(24.8, 18.0),
                    at(20.0, 22.5),
                ],
                bright,
            );
            p.rect_filled(
                Rect::from_min_max(at(12.2, 24.25), at(27.8, 27.0)),
                0.8 * k,
                bright,
            );
            diamond(p, at(20.0, 20.0), 2.4 * k, rgb(220, 107, 150));
            for (x, y) in [(9.0, 14.5), (20.0, 11.0), (31.0, 14.5)] {
                p.circle_filled(at(x, y), 1.55 * k, bright);
            }
        }
        Crest::Creator => {
            diamond(p, at(20.0, 19.0), 10.2 * k, color);
            poly(p, &[at(20.0, 7.0), at(20.0, 19.0), at(12.65, 19.0)], bright);
            poly(
                p,
                &[at(20.0, 19.0), at(27.35, 19.0), at(20.0, 31.0)],
                rgb(109, 103, 230),
            );
            diamond(p, at(20.0, 18.9), 3.3 * k, rgb(255, 241, 251));
            shine(p, at(30.0, 12.5), 2.7 * k, rgb(255, 222, 155));
            shine(p, at(10.5, 23.0), 2.15 * k, rgb(165, 230, 255));
        }
        Crest::Ambassador => {
            p.circle_stroke(at(20.0, 18.8), 8.7 * k, Stroke::new(1.45 * k, bright));
            line(p, [at(12.0, 19.0), at(28.0, 19.0)], k, color);
            for side in [15.4, 24.6] {
                curve(
                    p,
                    [
                        at(20.0, 10.0),
                        at(side, 15.0),
                        at(side, 23.0),
                        at(20.0, 27.5),
                    ],
                    k,
                    color,
                );
            }
            shine(p, at(29.3, 11.0), 3.3 * k, bright);
        }
        Crest::Pioneer => {
            poly(
                p,
                &[
                    at(7.0, 26.0),
                    at(18.0, 11.0),
                    at(24.0, 20.0),
                    at(28.0, 16.0),
                    at(34.0, 26.0),
                ],
                color,
            );
            poly(
                p,
                &[
                    at(14.0, 16.6),
                    at(18.0, 11.0),
                    at(22.1, 17.4),
                    at(18.1, 16.2),
                ],
                bright,
            );
            diamond(p, at(28.7, 10.0), 3.8 * k, bright);
        }
        Crest::Age => {
            p.circle_filled(at(20.0, 18.0), 9.2 * k, bright);
            p.circle_filled(at(20.0, 18.0), 7.3 * k, ink);
            line(p, [at(20.0, 12.5), at(20.0, 18.0)], 1.5 * k, bright);
            line(p, [at(20.0, 18.0), at(24.5, 20.0)], 1.5 * k, color);
        }
        Crest::Multistream => {
            p.rect_filled(
                Rect::from_min_max(at(9.0, 11.0), at(24.0, 22.0)),
                2.5 * k,
                color,
            );
            p.rect_filled(
                Rect::from_min_max(at(16.0, 16.0), at(31.0, 27.0)),
                2.5 * k,
                bright,
            );
            poly(p, &[at(22.0, 18.5), at(22.0, 24.5), at(27.0, 21.5)], ink);
        }
        Crest::Regular => {
            for (x, y, radius) in [(20.0, 13.2, 3.8), (11.5, 16.5, 2.6), (28.5, 16.5, 2.6)] {
                p.circle_filled(at(x, y), radius * k, bright);
                p.circle_filled(at(x, y + radius * 2.25), radius * 1.23 * k, color);
            }
        }
        Crest::NightOwl => {
            poly(
                p,
                &[
                    at(10.0, 11.0),
                    at(20.0, 14.0),
                    at(30.0, 11.0),
                    at(28.5, 24.5),
                    at(20.0, 29.0),
                    at(11.5, 24.5),
                ],
                color,
            );
            for x in [15.8, 24.2] {
                p.circle_filled(at(x, 19.0), 4.0 * k, bright);
                p.circle_filled(at(x, 19.0), 1.8 * k, ink);
            }
            diamond(p, at(20.0, 24.0), 2.4 * k, bright);
        }
        Crest::Lan => {
            line(p, [at(20.0, 12.0), at(20.0, 21.0)], 1.8 * k, bright);
            line(p, [at(12.0, 21.0), at(28.0, 21.0)], 1.8 * k, bright);
            for x in [12.0, 28.0] {
                line(p, [at(x, 21.0), at(x, 24.0)], 1.8 * k, bright);
            }
            for (x, y) in [(20.0, 11.0), (12.0, 25.0), (28.0, 25.0)] {
                p.rect_filled(
                    Rect::from_center_size(at(x, y), Vec2::splat(6.0 * k)),
                    1.4 * k,
                    color,
                );
            }
        }
        Crest::Challenges => {
            // Trophy cup with handles, stem, and pedestal.
            poly(
                p,
                &[
                    at(12.5, 11.0),
                    at(27.5, 11.0),
                    at(25.2, 20.0),
                    at(20.0, 22.5),
                    at(14.8, 20.0),
                ],
                bright,
            );
            for side in [-1.0_f32, 1.0] {
                curve(
                    p,
                    [
                        at(20.0 + side * 7.2, 12.6),
                        at(20.0 + side * 11.2, 13.0),
                        at(20.0 + side * 10.6, 18.4),
                        at(20.0 + side * 5.6, 18.8),
                    ],
                    1.3 * k,
                    color,
                );
            }
            line(p, [at(20.0, 21.8), at(20.0, 25.6)], 2.2 * k, color);
            p.rect_filled(
                Rect::from_min_max(at(14.5, 25.2), at(25.5, 27.6)),
                1.0 * k,
                bright,
            );
            diamond(p, at(20.0, 15.8), 2.5 * k, ink);
        }
        Crest::Faction(faction) => match faction {
            Faction::Aurora => {
                shine(p, at(19.7, 18.3), 9.0 * k, bright);
                diamond(p, at(11.0, 24.0), 2.4 * k, color);
                diamond(p, at(28.6, 12.0), 2.4 * k, color);
            }
            Faction::Forge => {
                poly(
                    p,
                    &[
                        at(9.0, 14.0),
                        at(29.0, 14.0),
                        at(26.5, 19.0),
                        at(21.5, 20.0),
                        at(26.0, 25.0),
                        at(13.0, 25.0),
                        at(17.6, 20.0),
                    ],
                    color,
                );
                line(p, [at(10.4, 14.0), at(29.0, 14.0)], 1.65 * k, bright);
            }
            Faction::Tide => {
                for y in [16.4, 22.0] {
                    curve(
                        p,
                        [
                            at(9.0, y),
                            at(16.0, y - 10.0),
                            at(21.0, y + 8.0),
                            at(31.0, y - 2.0),
                        ],
                        2.1 * k,
                        if y < 18.0 { bright } else { color },
                    );
                }
            }
            Faction::Grove => {
                p.circle_filled(at(15.5, 17.2), 5.6 * k, color);
                p.circle_filled(at(24.0, 14.5), 6.4 * k, bright);
                line(p, [at(17.0, 26.0), at(24.0, 14.0)], 1.5 * k, ink);
                line(p, [at(20.0, 21.0), at(14.8, 16.8)], 1.1 * k, ink);
            }
        },
    }
    if let Some(level) = level {
        for index in 0..level {
            let x = 20.0 + (f32::from(index) - (f32::from(level) - 1.0) * 0.5) * 3.8;
            diamond(p, at(x, 30.5), 1.5 * k, bright);
        }
    }
}
