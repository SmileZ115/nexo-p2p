use std::{f32::consts::TAU, time::Duration};

use eframe::egui::{self, Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

use crate::profile::AvatarFrame;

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

pub(super) fn brazil(ui: &egui::Ui, p: &Painter, rect: Rect) {
    let time = clock(ui, rect);
    let scale = (rect.height() / 48.0).min(1.5);
    let origin = rect.right_center() - Vec2::new(114.0, 24.0) * scale;
    let at = |x, y| origin + Vec2::new(x, y) * scale;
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
            mix(rgb(13, 97, 63), rgb(46, 181, 91), a).gamma_multiply((i as f32 / 4.0).min(1.0)),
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
