use std::{f32::consts::TAU, time::Duration};

use eframe::egui::{self, Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

use crate::profile::{AvatarFrame, Nameplate};

use super::{
    profile_decor::{curve, diamond, line, poly, rgb, shine},
    profile_ui::mix,
};

fn clock(ui: &egui::Ui, rect: Rect) -> f32 {
    if ui.is_rect_visible(rect) {
        ui.ctx().request_repaint_after(Duration::from_millis(21));
    }
    ui.input(|input| input.time as f32)
}

pub(super) fn face_outline(rect: Rect, frame: AvatarFrame) -> Vec<Pos2> {
    (0..48)
        .map(|step| {
            let angle = step as f32 * TAU / 48.0;
            let (s, c) = angle.sin_cos();
            let offset = match frame {
                AvatarFrame::Heart => {
                    let curves = [
                        [
                            Vec2::new(0.0, -0.28),
                            Vec2::new(0.28, -0.61),
                            Vec2::new(0.63, -0.40),
                            Vec2::new(0.48, -0.04),
                        ],
                        [
                            Vec2::new(0.48, -0.04),
                            Vec2::new(0.40, 0.17),
                            Vec2::new(0.09, 0.41),
                            Vec2::new(0.0, 0.42),
                        ],
                        [
                            Vec2::new(0.0, 0.42),
                            Vec2::new(-0.09, 0.41),
                            Vec2::new(-0.40, 0.17),
                            Vec2::new(-0.48, -0.04),
                        ],
                        [
                            Vec2::new(-0.48, -0.04),
                            Vec2::new(-0.63, -0.40),
                            Vec2::new(-0.28, -0.61),
                            Vec2::new(0.0, -0.28),
                        ],
                    ];
                    let [a, b, c, d] = curves[step / 12];
                    let t = (step % 12) as f32 / 12.0;
                    let u = 1.0 - t;
                    a * u.powi(3) + b * (3.0 * t * u * u) + c * (3.0 * t * t * u) + d * t.powi(3)
                }
                AvatarFrame::Square => {
                    Vec2::new(c.signum() * c.abs().sqrt(), s.signum() * s.abs().sqrt()) * 0.49
                }
                _ => Vec2::new(c, s) * 0.5,
            };
            rect.center() + offset * rect.size()
        })
        .collect()
}

fn heart(p: &Painter, center: Pos2, size: f32, color: Color32) {
    let at = |x, y| center + Vec2::new(x, y) * size;
    p.circle_filled(at(-0.23, -0.14), size * 0.29, color);
    p.circle_filled(at(0.23, -0.14), size * 0.29, color);
    poly(
        p,
        &[at(-0.48, -0.03), at(0.48, -0.03), at(0.0, 0.53)],
        color,
    );
}

pub(super) fn frame(ui: &egui::Ui, rect: Rect, frame: AvatarFrame) {
    let p = ui.painter();
    let time = clock(ui, rect);
    let r = rect.width() * 0.5;
    let unit = (r / 23.0).clamp(0.55, 1.5);
    let center = rect.center();
    let rim = face_outline(rect.shrink(3.1), frame);
    let (bright, accent) = match frame {
        AvatarFrame::Heart => (rgb(255, 147, 215), rgb(196, 55, 135)),
        AvatarFrame::Square => (rgb(130, 236, 253), rgb(98, 122, 241)),
        AvatarFrame::Holiday => (rgb(166, 243, 194), rgb(25, 120, 89)),
        AvatarFrame::Flower => (rgb(255, 185, 219), rgb(174, 118, 220)),
        AvatarFrame::Clouds => (rgb(210, 246, 255), rgb(111, 164, 236)),
        AvatarFrame::Fire => (rgb(255, 214, 132), rgb(234, 73, 59)),
        _ => (rgb(215, 175, 255), rgb(89, 139, 246)),
    };
    p.add(Shape::closed_line(
        rim.clone(),
        Stroke::new(4.2 * unit, accent.gamma_multiply(0.72)),
    ));
    let sweep = (time * 0.24).fract();
    for (step, (from, to)) in rim
        .iter()
        .copied()
        .zip(rim.iter().copied().cycle().skip(1))
        .enumerate()
    {
        let angle = (step as f32 / rim.len() as f32 - sweep) * TAU;
        let tone = (angle.cos() * 0.5 + 0.5).powi(3);
        line(
            p,
            [from, to],
            1.8 * unit,
            mix(accent, bright, 0.27 + tone * 0.73),
        );
    }

    match frame {
        AvatarFrame::Heart => {
            let shimmer = 0.64 + 0.22 * (time * 1.4).sin();
            let inset = face_outline(rect.shrink(4.9), frame);
            p.add(Shape::closed_line(
                inset,
                Stroke::new(0.8 * unit, rgb(255, 214, 183).gamma_multiply(shimmer)),
            ));
            for side in [-1.0, 1.0] {
                let jewel = center + Vec2::new(0.48 * side, -0.64) * r;
                p.circle_filled(jewel, 2.2 * unit, rgb(193, 59, 122));
                p.circle_filled(jewel, 1.45 * unit, rgb(255, 194, 215));
                shine(
                    p,
                    jewel + Vec2::new(1.4 * side, -1.3) * unit,
                    2.0 * unit,
                    Color32::WHITE.gamma_multiply(shimmer),
                );
            }
        }
        AvatarFrame::Square => {
            for corner in [
                Vec2::new(-1.0, -1.0),
                Vec2::new(1.0, -1.0),
                Vec2::new(-1.0, 1.0),
                Vec2::new(1.0, 1.0),
            ] {
                let point = center + corner * (r * 0.68);
                line(
                    p,
                    [point - Vec2::X * corner.x * 5.0 * unit, point],
                    1.4 * unit,
                    bright,
                );
                line(
                    p,
                    [point, point - Vec2::Y * corner.y * 5.0 * unit],
                    1.4 * unit,
                    bright,
                );
                diamond(p, point, 1.8 * unit, Color32::WHITE.gamma_multiply(0.75));
            }
        }
        AvatarFrame::Holiday => {
            for (i, phase) in [0.05_f32, 0.14, 0.23, 0.32, 0.41, 0.55, 0.68, 0.82, 0.96]
                .into_iter()
                .enumerate()
            {
                let at = center + Vec2::angled(phase * TAU) * (r - 2.8);
                let tint = [rgb(249, 97, 118), rgb(255, 217, 126), rgb(157, 243, 194)][i % 3];
                let pulse = 0.7 + 0.25 * (time * 2.2 + i as f32 * 0.9).sin();
                p.circle_filled(at, 3.8 * unit, tint.gamma_multiply(0.32 * pulse));
                p.circle_filled(at, 1.6 * unit, tint.gamma_multiply(pulse));
            }
            santa_hat(p, center + Vec2::new(0.40, -0.76) * r, r * 0.88, time);
        }
        AvatarFrame::Flower => {
            for (i, phase) in [0.34_f32, 0.43, 0.84, 0.92].into_iter().enumerate() {
                let at = center + Vec2::angled(phase * TAU) * (r - 2.55);
                let petals = 2.45 * unit + (time * 1.7 + i as f32).sin() * 0.28 * unit;
                for petal in 0..5 {
                    let direction = Vec2::angled(petal as f32 * TAU / 5.0 + time * 0.26);
                    p.circle_filled(at + direction * petals, petals * 0.76, bright);
                }
                p.circle_filled(at, 1.45 * unit, rgb(255, 222, 136));
            }
        }
        AvatarFrame::Clouds => {
            for (i, phase) in [0.14_f32, 0.62, 0.89].into_iter().enumerate() {
                let at = center
                    + Vec2::angled(phase * TAU) * (r - 4.2)
                    + Vec2::Y * (time * 1.5 + i as f32).sin() * unit;
                for (x, y, radius) in [(-3.0, 1.0, 2.7), (0.0, -1.0, 3.9), (4.0, 1.2, 2.5)] {
                    p.circle_filled(
                        at + Vec2::new(x, y) * unit,
                        radius * unit,
                        bright.gamma_multiply(0.84),
                    );
                }
            }
        }
        AvatarFrame::Fire => {
            flame_rim(p, center, r, time);
        }
        AvatarFrame::Spin => {
            for j in 0..3 {
                let phase = (sweep + j as f32 / 3.0).fract();
                let trail = |offset| center + Vec2::angled((phase + offset) * TAU) * (r - 2.3);
                curve(
                    p,
                    [trail(-0.12), trail(-0.09), trail(-0.035), trail(0.0)],
                    2.9 * unit,
                    bright.gamma_multiply(0.67),
                );
                shine(p, trail(0.0), 3.2 * unit, Color32::WHITE);
            }
        }
        _ => {}
    }

    if frame == AvatarFrame::Fire {
        return;
    }
    for index in 0..3 {
        let life = (time * 0.38 + index as f32 / 3.0).fract();
        let side = if index % 2 == 0 { 1.0 } else { -1.0 };
        let point = center + Vec2::new(side * (0.67 + life * 0.14), 0.66 - life * 1.46) * r;
        let opacity = (std::f32::consts::PI * life).sin().powi(2) * 0.73;
        let tint = bright.gamma_multiply(opacity);
        if frame == AvatarFrame::Heart {
            heart(p, point, 3.3 * unit, tint);
        } else {
            shine(p, point, 2.3 * unit, tint);
        }
    }
}

fn santa_hat(p: &Painter, center: Pos2, size: f32, time: f32) {
    let angle = -0.30 + (time * 2.1).sin() * 0.035;
    let axis = Vec2::angled(angle);
    let up = Vec2::new(-axis.y, axis.x);
    let at = |x: f32, y: f32| center + (axis * x + up * y) * size;
    let shell = [
        at(-0.52, 0.17),
        at(-0.39, -0.23),
        at(-0.16, -0.58),
        at(0.17, -0.65),
        at(0.56, -0.29),
        at(0.44, 0.18),
    ];
    poly(p, &shell, rgb(185, 32, 61));
    poly(
        p,
        &[shell[1], shell[2], shell[3], at(0.29, 0.05), shell[0]],
        rgb(232, 59, 81),
    );
    curve(
        p,
        [shell[0], at(-0.49, -0.28), at(-0.14, -0.72), shell[3]],
        0.055 * size,
        rgb(255, 135, 152),
    );
    line(
        p,
        [at(-0.44, 0.16), at(0.43, 0.16)],
        size * 0.25,
        rgb(209, 215, 233),
    );
    for tuft in 0..7 {
        let x = -0.43 + tuft as f32 * 0.142;
        p.circle_filled(at(x, 0.12), size * 0.125, rgb(255, 248, 232));
    }
    p.circle_filled(at(0.56, -0.29), size * 0.164, rgb(219, 223, 238));
    p.circle_filled(at(0.54, -0.33), size * 0.128, rgb(255, 250, 239));
}

fn flame_rim(p: &Painter, center: Pos2, r: f32, time: f32) {
    use egui::epaint::Mesh;

    let hot = rgb(255, 240, 178);
    let amber = rgb(255, 147, 48);
    let coal = rgb(224, 61, 28);
    for scale in [0.42_f32, 0.82, 1.0] {
        let mut mesh = Mesh::default();
        for column in 0..=36 {
            let x = column as f32 / 36.0;
            let radial = Vec2::angled((0.018 + x * 0.464) * TAU);
            let taper = (std::f32::consts::PI * x).sin().max(0.0).powf(0.65);
            let noise = (x * 32.0 + time * 3.6).sin() * 0.46
                + (x * 55.0 - time * 4.4).sin() * 0.30
                + (x * 12.0 - time * 2.1).sin() * 0.24;
            let height = r * (0.15 + taper * (0.22 + noise * 0.18)) * scale;
            let base = center + radial * (r * 0.94);
            let bend = Vec2::new(height * (0.19 * (x * 9.0 + time * 3.0).sin()), -height);
            let heat = taper * (0.79 + 0.21 * noise);
            for (fraction, tint) in [
                (0.0, coal.gamma_multiply(0.20 * heat)),
                (0.15, mix(amber, hot, 1.0 - scale).gamma_multiply(heat)),
                (0.42, amber.gamma_multiply(heat * 0.83)),
                (0.74, coal.gamma_multiply(heat * 0.50)),
                (1.0, egui::Color32::TRANSPARENT),
            ] {
                mesh.colored_vertex(base + bend * fraction, tint);
            }
            if column > 0 {
                let row = (column - 1) * 5;
                for i in row..row + 4 {
                    mesh.add_triangle(i, i + 5, i + 1);
                    mesh.add_triangle(i + 1, i + 5, i + 6);
                }
            }
        }
        p.add(Shape::mesh(mesh));
    }
    for seed in 0..7 {
        let life = (time * (0.36 + seed as f32 * 0.017) + seed as f32 * 0.157).fract();
        let angle = (0.12 + seed as f32 * 0.045) * TAU;
        let at = center
            + Vec2::angled(angle) * r * 0.92
            + Vec2::new((life * 7.0 + seed as f32).sin() * 0.12, -life * 0.76) * r;
        let fade = (std::f32::consts::PI * life).sin().powi(2);
        p.circle_filled(
            at,
            r * (0.056 - life * 0.020),
            amber.gamma_multiply(fade * 0.24),
        );
        p.circle_filled(
            at,
            r * (0.029 - life * 0.012),
            hot.gamma_multiply(fade * 0.80),
        );
    }
}

pub(super) fn plate(ui: &egui::Ui, p: &Painter, rect: Rect, plate: Nameplate) {
    let time = clock(ui, rect);
    let scale = (rect.height() / 48.0).min(1.5);
    let origin = rect.right_center() - Vec2::new(114.0, 24.0) * scale;
    let at = |x, y| origin + Vec2::new(x, y) * scale;
    match plate {
        Nameplate::Paws => {
            let tap = ((time * 2.0).cos() * 0.5 + 0.5).powi(2);
            for (side, skin, pad) in [
                (-1.0, rgb(233, 172, 219), rgb(155, 79, 144)),
                (1.0, rgb(251, 212, 207), rgb(204, 106, 148)),
            ] {
                let center = at(79.0 + side * (17.0 - tap * 9.5), 28.0 + tap * 1.5);
                let local = |x, y| center + Vec2::new(x * side, y) * scale;
                p.circle_filled(center + Vec2::Y * 6.0 * scale, 11.6 * scale, skin);
                p.circle_filled(center, 10.2 * scale, skin);
                for (x, y) in [(-6.0, -8.7), (0.0, -11.0), (6.0, -8.7)] {
                    p.circle_filled(local(x, y), 3.9 * scale, skin);
                    p.circle_filled(local(x, y), 1.85 * scale, pad);
                }
                heart(p, center, 8.0 * scale, pad);
            }
            shine(
                p,
                at(79.0, 9.0),
                (2.0 + tap * 3.0) * scale,
                rgb(255, 226, 243).gamma_multiply(0.54 + tap * 0.38),
            );
            heart(
                p,
                at(51.0, 14.0 - tap * 3.0),
                3.0 * scale,
                rgb(254, 176, 227),
            );
        }
        Nameplate::Nebula => {
            for j in 0..12 {
                let step = j as f32;
                let x = 27.0 + step * 6.7;
                let y = 25.0 + (step * 0.64 + time * 0.48).sin() * 8.8;
                let c = mix(rgb(82, 156, 247), rgb(241, 124, 244), step / 11.0);
                for (radius, strength) in [(15.0, 0.052), (11.0, 0.066), (7.0, 0.094)] {
                    p.circle_filled(at(x, y), radius * scale, c.gamma_multiply(strength));
                }
            }
            curve(
                p,
                [
                    at(41.0, 34.0),
                    at(70.0, 8.0),
                    at(72.0, 38.0),
                    at(109.0, 14.0),
                ],
                2.2 * scale,
                rgb(219, 181, 255).gamma_multiply(0.50),
            );
            for (x, y, size) in [
                (52.0, 17.0, 1.5),
                (72.0, 29.0, 2.0),
                (91.0, 13.0, 3.6),
                (108.0, 36.0, 1.8),
            ] {
                shine(
                    p,
                    at(x, y),
                    size * scale,
                    rgb(225, 217, 255).gamma_multiply(0.66 + 0.23 * (time + x).sin()),
                );
            }
        }
        Nameplate::Digital => {
            for column in 0..9 {
                let x = 43.0 + column as f32 * 7.5;
                let head = (time * (9.0 + column as f32 % 3.0 * 2.3) + x * 4.8).rem_euclid(48.0);
                for digit in 0..4 {
                    let y = (head - digit as f32 * 9.0).rem_euclid(48.0);
                    p.text(
                        at(x, y),
                        egui::Align2::CENTER_CENTER,
                        if (column + digit) % 2 == 0 { "1" } else { "0" },
                        egui::FontId::monospace(7.4 * scale),
                        rgb(133, 255, 169).gamma_multiply(0.92 - digit as f32 * 0.20),
                    );
                }
            }
        }
        Nameplate::Ravens => {
            for (x, y, size) in [(47.0, 36.0, 7.5), (83.0, 29.0, 11.0), (105.0, 39.0, 7.0)] {
                let edge = rgb(225, 79, 105).gamma_multiply(0.68);
                let shadow = rgb(100, 30, 58);
                for (dx, dy, rad) in [(-0.68, 0.19, 0.68), (0.0, -0.06, 0.92), (0.75, 0.23, 0.53)] {
                    let center = at(x + dx * size, y + dy * size);
                    p.circle_filled(center, rad * size * scale + 0.8, edge);
                    p.circle_filled(center, rad * size * scale, shadow);
                }
            }
            for (x, y, width) in [(63.0, 14.0, 9.0), (92.0, 11.0, 12.0), (106.0, 19.0, 7.0)] {
                let wing = (time * 3.2 + x).sin() * 2.5;
                let ink = rgb(22, 15, 34);
                curve(
                    p,
                    [
                        at(x - width, y - wing),
                        at(x - width * 0.35, y - 5.0),
                        at(x - 2.4, y + 3.5),
                        at(x, y + 2.0),
                    ],
                    2.0 * scale,
                    ink,
                );
                curve(
                    p,
                    [
                        at(x, y + 2.0),
                        at(x + 4.0, y + 0.8),
                        at(x + width * 0.55, y - 6.0),
                        at(x + width, y - wing),
                    ],
                    2.0 * scale,
                    ink,
                );
                diamond(p, at(x, y + 2.8), 2.8 * scale, ink);
            }
        }
        Nameplate::Brazil => {
            let wave = |x: f32| (x * 0.06 + time * 1.8).sin() * 2.0;
            for i in 0..12 {
                let x = 37.0 + i as f32 * 6.25;
                let right = x + 6.25;
                let a = (wave(x) * 0.25 + 0.5).clamp(0.0, 1.0);
                poly(
                    p,
                    &[
                        at(x, 9.0 + wave(x)),
                        at(right, 9.0 + wave(right)),
                        at(right, 39.0 + wave(right)),
                        at(x, 39.0 + wave(x)),
                    ],
                    mix(rgb(13, 97, 63), rgb(46, 181, 91), a)
                        .gamma_multiply((i as f32 / 4.0).min(1.0)),
                );
            }
            let y = 24.0 + wave(86.0);
            poly(
                p,
                &[
                    at(63.0, y),
                    at(86.0, y - 12.0),
                    at(108.0, y),
                    at(86.0, y + 12.0),
                ],
                rgb(251, 216, 76),
            );
            p.circle_filled(at(86.0, y), 7.5 * scale, rgb(41, 73, 166));
            curve(
                p,
                [
                    at(79.1, y - 2.0),
                    at(83.2, y - 3.3),
                    at(90.2, y + 0.3),
                    at(92.7, y + 2.4),
                ],
                1.5 * scale,
                rgb(250, 252, 251),
            );
            p.circle_filled(at(86.0, y + 3.8), 0.7 * scale, Color32::WHITE);
        }
        _ => {}
    }
}
