use std::f32::consts::TAU;

use eframe::egui::{
    self, Align, Color32, Mesh, Painter, Pos2, Rect, RichText, Sense, Shape, Stroke, Vec2,
    epaint::CubicBezierShape,
};

use crate::profile::{AGE_LABELS, AvatarFrame, BadgeLevels, Faction, Nameplate};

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

fn gradient_plate(p: &Painter, rect: Rect, left: Color32, middle: Color32, right: Color32) {
    let radius = 9.0_f32.min(rect.height() * 0.5);
    let mut mesh = Mesh::default();
    let color = |x: f32| {
        let t = (x - rect.left()) / rect.width();
        if t <= 0.49 {
            mix(left, middle, t / 0.49)
        } else {
            mix(middle, right, (t - 0.49) / 0.51)
        }
    };
    let top = rect.top() + radius;
    let bottom = rect.bottom() - radius;
    let x_min = rect.left() + radius;
    let x_max = rect.right() - radius;
    // The fifth point on each arc also starts or ends a straight edge.
    mesh.colored_vertex(rect.center(), color(rect.center().x));
    for (x, y, quadrant) in [
        (x_max, top, 3.0),
        (x_max, bottom, 0.0),
        (x_min, bottom, 1.0),
        (x_min, top, 2.0),
    ] {
        for detail in 0..=5 {
            let angle = (quadrant + detail as f32 / 5.0) * TAU / 4.0;
            let pos = Pos2::new(x, y) + Vec2::angled(angle) * radius;
            mesh.colored_vertex(pos, color(pos.x));
        }
    }
    let last = mesh.vertices.len() as u32 - 1;
    for i in 1..last {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, last, 1);
    p.add(Shape::mesh(mesh));
}

pub(super) fn nameplate(ui: &egui::Ui, rect: Rect, plate: Nameplate, hovered: bool) {
    let theme = palette(ui.ctx());
    let (mid, far, edge) = match plate {
        Nameplate::Default => {
            if hovered {
                ui.painter().rect_filled(rect, 9.0, theme.surface);
            }
            return;
        }
        Nameplate::Aurora => (rgb(29, 54, 71), rgb(29, 91, 106), rgb(106, 228, 214)),
        Nameplate::Ember => (rgb(68, 36, 56), rgb(116, 51, 47), rgb(255, 164, 100)),
        Nameplate::Orbit => (rgb(49, 37, 81), rgb(83, 55, 131), rgb(197, 169, 255)),
        Nameplate::Paws => (rgb(63, 40, 72), rgb(113, 60, 105), rgb(253, 170, 222)),
        Nameplate::Nebula => (rgb(40, 35, 88), rgb(48, 44, 116), rgb(167, 157, 255)),
        Nameplate::Digital => (rgb(16, 51, 48), rgb(16, 86, 58), rgb(106, 255, 145)),
        Nameplate::Ravens => (rgb(57, 27, 45), rgb(103, 37, 54), rgb(247, 111, 139)),
        Nameplate::Brazil => (rgb(21, 53, 50), rgb(22, 101, 61), rgb(250, 212, 93)),
    };
    let p = ui.painter();
    p.rect_filled(rect, 10.0, theme.crust);
    let border = mix(theme.border, edge, if hovered { 0.72 } else { 0.38 });
    p.rect_stroke(
        rect,
        10.0,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );
    let inner = rect.shrink(1.0);
    // Keep the left half close to neutral so existing custom nick colors stay readable.
    let (base, center, end) = if ui.visuals().dark_mode {
        (dark(mid, 0.80), dark(mid, 0.42), far)
    } else {
        (
            theme.surface,
            mix(theme.surface, edge, 0.18),
            mix(theme.surface, far, 0.45),
        )
    };
    gradient_plate(
        p,
        inner,
        base,
        center,
        if hovered { light(end, 0.07) } else { end },
    );
    let art = p.with_clip_rect(rect.shrink(4.0));
    let scale = (rect.height() / 48.0).min(1.50);
    let origin = rect.right_center() - Vec2::new(117.0 * scale, 24.0 * scale);
    let at = |x, y| origin + Vec2::new(x, y) * scale;
    if hovered {
        let from = inner.left_top() + Vec2::new(11.0, 2.0);
        let to = Pos2::new(inner.right() - 11.0, from.y);
        line(&art, [from, to], 0.75, edge.gamma_multiply(0.45));
    }

    match plate {
        Nameplate::Aurora => {
            // Broad northern lights, a lit ridge and a darker foreground.
            for (height, width, color) in [
                (0.0, 14.0, rgb(76, 232, 190).gamma_multiply(0.17)),
                (-1.5, 6.0, rgb(123, 249, 215).gamma_multiply(0.42)),
                (-3.0, 1.2, rgb(194, 255, 233).gamma_multiply(0.77)),
            ] {
                curve(
                    &art,
                    [
                        at(24.0, 30.0 + height),
                        at(61.0, 37.0 + height),
                        at(68.0, 7.0 + height),
                        at(105.0, 9.0 + height),
                    ],
                    width * scale,
                    color,
                );
            }
            curve(
                &art,
                [
                    at(47.0, 29.0),
                    at(69.0, 30.0),
                    at(80.0, 14.0),
                    at(104.0, 17.0),
                ],
                1.4 * scale,
                rgb(174, 151, 255).gamma_multiply(0.65),
            );
            let rock = rgb(33, 79, 102);
            let snow = rgb(130, 209, 225);
            poly(
                &art,
                &[at(41.0, 44.0), at(65.0, 24.0), at(82.0, 44.0)],
                rock,
            );
            poly(
                &art,
                &[at(72.0, 44.0), at(93.0, 25.0), at(111.0, 44.0)],
                rgb(27, 60, 94),
            );
            poly(
                &art,
                &[
                    at(57.0, 31.0),
                    at(65.0, 24.0),
                    at(71.0, 31.5),
                    at(64.0, 29.5),
                ],
                snow,
            );
            poly(
                &art,
                &[
                    at(85.0, 32.0),
                    at(93.0, 25.0),
                    at(99.0, 32.0),
                    at(94.0, 30.0),
                ],
                snow.gamma_multiply(0.75),
            );
            shine(&art, at(73.0, 9.0), 2.5 * scale, rgb(199, 251, 242));
            art.circle_filled(at(51.0, 13.0), 0.85 * scale, rgb(161, 223, 255));
        }
        Nameplate::Ember => {
            // The central flame stays solid at compact sizes, while the two trails fade behind it.
            curve(
                &art,
                [
                    at(21.0, 34.0),
                    at(58.0, 43.0),
                    at(60.0, 14.0),
                    at(101.0, 13.0),
                ],
                8.0 * scale,
                rgb(250, 97, 97).gamma_multiply(0.20),
            );
            curve(
                &art,
                [
                    at(34.0, 36.0),
                    at(56.0, 35.0),
                    at(72.0, 22.0),
                    at(101.0, 15.0),
                ],
                1.1 * scale,
                rgb(246, 132, 119).gamma_multiply(0.52),
            );
            let flame = [
                at(85.0, 39.0),
                at(77.0, 34.0),
                at(75.0, 27.0),
                at(80.0, 19.0),
                at(83.0, 25.0),
                at(88.0, 17.0),
                at(88.0, 7.0),
                at(97.0, 17.0),
                at(98.0, 25.0),
                at(104.0, 21.0),
                at(105.0, 29.0),
                at(101.0, 36.0),
                at(94.0, 40.0),
            ];
            art.add(Shape::closed_line(
                flame.to_vec(),
                Stroke::new(5.4 * scale, rgb(242, 88, 87).gamma_multiply(0.36)),
            ));
            // A fan from the center fills the flame without filling its notched silhouette.
            let center = at(91.0, 31.0);
            for edge in flame
                .iter()
                .copied()
                .zip(flame.iter().copied().cycle().skip(1))
            {
                let tint = if edge.0.y < center.y {
                    rgb(255, 158, 87)
                } else {
                    rgb(234, 92, 73)
                };
                poly(&art, &[center, edge.0, edge.1], tint);
            }
            poly(
                &art,
                &[
                    at(84.0, 34.0),
                    at(89.0, 24.0),
                    at(93.0, 20.0),
                    at(97.0, 30.0),
                    at(95.0, 36.0),
                    at(90.0, 38.0),
                ],
                rgb(255, 220, 143),
            );
            for (x, y, size) in [
                (68.0, 14.0, 2.2),
                (105.0, 11.0, 2.4),
                (57.0, 32.0, 1.2),
                (109.0, 34.0, 1.3),
            ] {
                diamond(&art, at(x, y), size * scale, rgb(255, 202, 139));
            }
        }
        Nameplate::Orbit => {
            let p_center = at(85.0, 24.0);
            art.circle_filled(
                p_center,
                20.0 * scale,
                rgb(157, 122, 245).gamma_multiply(0.14),
            );
            curve(
                &art,
                [
                    at(53.0, 36.0),
                    at(24.0, 26.0),
                    at(105.0, 2.0),
                    at(109.0, 17.0),
                ],
                1.4 * scale,
                rgb(161, 134, 240).gamma_multiply(0.77),
            );
            art.circle_filled(p_center, 13.6 * scale, rgb(124, 82, 200));
            art.circle_filled(
                p_center - Vec2::new(2.0, 2.0) * scale,
                11.6 * scale,
                rgb(175, 127, 230),
            );
            art.circle_filled(
                p_center - Vec2::new(4.8, 4.2) * scale,
                7.8 * scale,
                rgb(205, 160, 252),
            );
            curve(
                &art,
                [
                    at(73.0, 22.0),
                    at(81.0, 29.0),
                    at(87.0, 24.0),
                    at(98.0, 21.0),
                ],
                2.0 * scale,
                rgb(142, 100, 215),
            );
            curve(
                &art,
                [
                    at(109.0, 17.0),
                    at(114.0, 27.0),
                    at(74.0, 40.0),
                    at(53.0, 36.0),
                ],
                2.4 * scale,
                rgb(228, 199, 255).gamma_multiply(0.85),
            );
            shine(&art, at(62.0, 14.0), 3.0 * scale, rgb(198, 228, 254));
            shine(&art, at(107.0, 34.0), 2.2 * scale, rgb(244, 207, 251));
            art.circle_filled(at(47.0, 28.0), 1.3 * scale, rgb(166, 205, 255));
        }
        Nameplate::Default => {}
        _ => profile_motion::plate(ui, &art, rect, plate),
    }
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
    for (level, crest, label, activity) in [
        (
            badges.broadcast,
            Crest::Studio,
            "Transmissão",
            "de transmissão",
        ),
        (badges.watch, Crest::Audience, "Audiência", "assistidas"),
    ] {
        let Some(index) = level.checked_sub(1).map(usize::from) else {
            continue;
        };
        let Some(hours) = BadgeLevels::HOURS.get(index) else {
            continue;
        };
        let color = [
            rgb(232, 157, 130),
            rgb(171, 211, 244),
            rgb(255, 198, 87),
            rgb(126, 239, 221),
        ][index];
        badge(
            ui,
            crest,
            label,
            format!("{hours} h {activity}"),
            color,
            Some(level),
        );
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
