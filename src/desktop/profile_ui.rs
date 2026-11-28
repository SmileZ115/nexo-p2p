use std::{f32::consts::TAU, sync::Arc, time::Duration};

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Sense, Shape, Stroke,
    Vec2,
    ecolor::Hsva,
    text::{LayoutJob, TextFormat},
};

use crate::profile::{AvatarFrame, BadgeLevels, Nameplate, NickEffect, NickFont, Profile};

use super::style::palette;

pub(super) fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    for (name, data) in [
        (
            "pixel",
            &include_bytes!("../../assets/fonts/PressStart2P-Regular.ttf")[..],
        ),
        (
            "brush",
            &include_bytes!("../../assets/fonts/CaveatBrush-Regular.ttf")[..],
        ),
        (
            "chunky",
            &include_bytes!("../../assets/fonts/LilitaOne-Regular.ttf")[..],
        ),
        (
            "glitch",
            &include_bytes!("../../assets/fonts/RubikGlitch-Regular.ttf")[..],
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), Arc::new(FontData::from_static(data)));
        let mut family = vec![name.into()];
        family.extend(fallback.iter().cloned());
        fonts.families.insert(FontFamily::Name(name.into()), family);
    }
    ctx.set_fonts(fonts);
}

fn family(font: NickFont) -> FontFamily {
    match font {
        NickFont::Default => FontFamily::Proportional,
        NickFont::Monospace => FontFamily::Monospace,
        NickFont::Pixel => FontFamily::Name("pixel".into()),
        NickFont::Handwritten => FontFamily::Name("brush".into()),
        NickFont::Chunky => FontFamily::Name("chunky".into()),
        NickFont::Glitch => FontFamily::Name("glitch".into()),
    }
}

pub(super) fn nick(
    ui: &mut egui::Ui,
    profile: &Profile,
    nick: &str,
    suffix: &str,
    size: f32,
    sense: Sense,
) -> egui::Response {
    let colors = palette(ui.ctx());
    let base = profile
        .color
        .map_or(colors.text, |[r, g, b]| Color32::from_rgb(r, g, b));
    let gradient_end = Color32::from(Hsva::new((Hsva::from(base).h + 0.31) % 1.0, 0.63, 1.0, 1.0));
    let time = if profile.effect == NickEffect::Prismatic {
        animated_time(ui)
    } else {
        0.0
    };
    let font_size = match profile.font {
        NickFont::Pixel => size * 0.80,
        NickFont::Handwritten => size * 1.20,
        _ => size,
    };
    let font_id = FontId::new(font_size, family(profile.font));
    let mut job = LayoutJob::default();
    let span = nick.chars().count().saturating_sub(1).max(1) as f32;
    if matches!(profile.effect, NickEffect::Default | NickEffect::Neon) {
        let face = if profile.effect == NickEffect::Neon {
            mix(base, Color32::WHITE, 0.68)
        } else {
            base
        };
        job.append(nick, 0.0, TextFormat::simple(font_id, face));
    } else {
        for (i, ch) in nick.chars().enumerate() {
            let position = i as f32 / span;
            let color = match profile.effect {
                NickEffect::Prismatic => rainbow(time * 0.17 + position),
                NickEffect::Gradient => mix(
                    if profile.color.is_some() {
                        base
                    } else {
                        Color32::from_rgb(255, 150, 200)
                    },
                    gradient_end,
                    position,
                ),
                NickEffect::Default | NickEffect::Neon => base,
            };
            job.append(
                ch.encode_utf8(&mut [0; 4]),
                0.0,
                TextFormat::simple(font_id.clone(), color),
            );
        }
    }
    let glow_job = (profile.effect == NickEffect::Neon).then(|| job.clone());
    let tag = profile.tag.label();
    if !tag.is_empty() {
        job.append(
            &format!(" {tag} "),
            5.0,
            TextFormat {
                font_id: FontId::proportional(size * 0.78),
                color: colors.accent,
                background: colors.surface,
                extra_letter_spacing: 0.4,
                ..Default::default()
            },
        );
    }
    job.append(
        suffix,
        0.0,
        TextFormat::simple(FontId::proportional(size), colors.text),
    );
    if let Some(mut glow_job) = glow_job {
        job.wrap.max_width = ui.available_width().max(0.0);
        job.wrap.max_rows = 1;
        glow_job.wrap = job.wrap.clone();
        let glow_galley = ui.fonts(|fonts| fonts.layout_job(glow_job));
        let galley = ui.fonts(|fonts| fonts.layout_job(job));
        let glow = ui.painter().add(Shape::Noop);
        let response = ui.add(
            egui::Label::new(galley.clone())
                .selectable(false)
                .sense(sense),
        );
        let [r, g, b, _] = base.to_array();
        let color = Color32::from_rgba_unmultiplied(r, g, b, 29);
        let outline = (0..8)
            .map(|i| {
                let angle = TAU * i as f32 / 8.0;
                Shape::galley_with_override_text_color(
                    response.rect.min + Vec2::angled(angle) * 1.0,
                    glow_galley.clone(),
                    color,
                )
            })
            .collect();
        ui.painter().set(glow, Shape::Vec(outline));
        response
    } else {
        ui.add(
            egui::Label::new(job)
                .truncate()
                .selectable(false)
                .sense(sense),
        )
    }
}

pub(super) fn avatar_frame(ui: &egui::Ui, rect: Rect, frame: AvatarFrame) {
    let (first, last) = match frame {
        AvatarFrame::Default => {
            ui.painter().circle_stroke(
                rect.center(),
                rect.width() * 0.5 - 0.8,
                Stroke::new(1.4_f32, palette(ui.ctx()).border),
            );
            return;
        }
        AvatarFrame::Copper => (
            Color32::from_rgb(255, 164, 115),
            Color32::from_rgb(255, 221, 141),
        ),
        AvatarFrame::Crystal => (
            Color32::from_rgb(148, 244, 255),
            Color32::from_rgb(182, 150, 253),
        ),
        AvatarFrame::Prism => (Color32::WHITE, Color32::WHITE),
    };
    let time = if frame == AvatarFrame::Prism {
        animated_time(ui) * 0.15
    } else {
        0.0
    };
    let radius = rect.width() / 2.0 - 1.0;
    let center = rect.center();
    ui.painter().circle_stroke(
        center,
        radius - 1.0,
        Stroke::new(3.0_f32, palette(ui.ctx()).mantle),
    );
    let point = |fraction: f32| center + Vec2::angled(fraction * TAU) * radius;
    for i in 0..48 {
        let step = i as f32 / 48.0;
        let color = if frame == AvatarFrame::Prism {
            rainbow(step + time)
        } else {
            mix(first, last, (1.0 + (step * TAU).sin()) * 0.5)
        };
        ui.painter().line_segment(
            [point(step), point(step + 1.0 / 48.0)],
            Stroke::new(2.0_f32, color),
        );
    }
    for fraction in [0.125, 0.625] {
        let center = point(fraction);
        let r = (radius * 0.15).clamp(2.0, 4.5);
        let points = [
            Vec2::new(0.0, -r),
            Vec2::new(r, 0.0),
            Vec2::new(0.0, r),
            Vec2::new(-r, 0.0),
        ];
        ui.painter().add(Shape::convex_polygon(
            points.into_iter().map(|offset| center + offset).collect(),
            if frame == AvatarFrame::Prism {
                rainbow(fraction + time)
            } else {
                last
            },
            Stroke::new(0.8_f32, palette(ui.ctx()).mantle),
        ));
    }
}

pub(super) fn nameplate(ui: &egui::Ui, rect: Rect, plate: Nameplate, hovered: bool) {
    let colors = palette(ui.ctx());
    let (background, accent) = match plate {
        Nameplate::Default => {
            if hovered {
                ui.painter().rect_filled(rect, 7.0, colors.surface);
            }
            return;
        }
        Nameplate::Aurora => (
            Color32::from_rgb(32, 74, 83),
            Color32::from_rgb(110, 249, 218),
        ),
        Nameplate::Ember => (
            Color32::from_rgb(99, 48, 44),
            Color32::from_rgb(255, 183, 112),
        ),
        Nameplate::Orbit => (
            Color32::from_rgb(66, 51, 108),
            Color32::from_rgb(195, 156, 255),
        ),
    };
    let surface = mix(colors.mantle, background, if hovered { 0.78 } else { 0.54 });
    let tint = mix(surface, accent, 0.44);
    ui.painter().rect_filled(rect, 7.0, surface);
    ui.painter().rect_stroke(
        rect,
        7.0,
        Stroke::new(1.0_f32, tint),
        egui::StrokeKind::Inside,
    );
    let center = rect.center();
    let right = rect.right() - 14.0;
    let y = 3.0 * (animated_time(ui) * 2.0).sin();
    let detail = ui.painter().with_clip_rect(rect.shrink(5.0));
    match plate {
        Nameplate::Aurora => {
            for i in 0..3 {
                let line = i as f32 * 4.5 + y;
                detail.add(egui::epaint::CubicBezierShape::from_points_stroke(
                    [
                        Pos2::new(right - 56.0, center.y + line),
                        Pos2::new(right - 36.0, center.y - 24.0 + line),
                        Pos2::new(right - 12.0, center.y + 14.0 + line),
                        Pos2::new(right + 12.0, center.y - 7.0 + line),
                    ],
                    false,
                    Color32::TRANSPARENT,
                    Stroke::new(1.3_f32, tint),
                ));
            }
        }
        Nameplate::Ember => {
            for i in 0..6 {
                let x = right - i as f32 * 6.0;
                let y = center.y + y * (i as f32 - 1.0) * 0.55;
                detail.circle_filled(egui::pos2(x, y), 1.0 + i as f32 * 0.25, tint);
            }
        }
        Nameplate::Orbit => {
            let center = egui::pos2(right - 11.0, center.y);
            for radius in [8.0, 13.0] {
                detail.circle_stroke(center, radius, Stroke::new(1.0_f32, tint));
            }
            detail.circle_filled(center + Vec2::angled(y) * 13.0, 2.6, accent);
        }
        Nameplate::Default => {}
    }
}

pub(super) fn badges(ui: &mut egui::Ui, badges: BadgeLevels, owner: bool, creator: bool) {
    if creator {
        badge(
            ui,
            "✦",
            Color32::from_rgb(255, 219, 134),
            "Criador do Janjinha",
        );
    }
    if owner {
        badge(ui, "◆", Color32::from_rgb(210, 172, 254), "Dono da sala");
    }
    for (level, icon, label) in [
        (badges.broadcast, "▶", "Transmissão"),
        (badges.watch, "◉", "Audiência"),
    ] {
        if let Some(hours) = level
            .checked_sub(1)
            .and_then(|index| BadgeLevels::HOURS.get(index as usize))
        {
            let colors = [
                Color32::from_rgb(222, 163, 123),
                Color32::from_rgb(195, 220, 233),
                Color32::from_rgb(249, 216, 114),
                Color32::from_rgb(161, 233, 245),
            ];
            badge(
                ui,
                icon,
                colors[usize::from(level - 1)],
                &format!("{label} · nível {level} · {hours} h"),
            );
        }
    }
}

fn badge(ui: &mut egui::Ui, mark: &str, color: Color32, label: &str) {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(23.0), Sense::hover());
    let surface = palette(ui.ctx()).mantle;
    ui.painter()
        .rect_filled(rect, 6.0, mix(surface, color, 0.21));
    ui.painter().rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0_f32, mix(surface, color, 0.62)),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        mark,
        FontId::proportional(12.0),
        color,
    );
    response.on_hover_text(label);
}

fn animated_time(ui: &egui::Ui) -> f32 {
    ui.ctx().request_repaint_after(Duration::from_millis(40));
    ui.input(|input| input.time) as f32
}

fn rainbow(hue: f32) -> Color32 {
    Hsva::new(hue.rem_euclid(1.0), 0.65, 1.0, 1.0).into()
}

fn mix(first: Color32, last: Color32, t: f32) -> Color32 {
    let blend = |a, b| (f32::from(a) * (1.0 - t) + f32::from(b) * t).round() as u8;
    Color32::from_rgb(
        blend(first.r(), last.r()),
        blend(first.g(), last.g()),
        blend(first.b(), last.b()),
    )
}
