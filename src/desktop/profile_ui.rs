use std::{borrow::Cow, f32::consts::TAU, sync::Arc, time::Duration};

use unicode_segmentation::UnicodeSegmentation;

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Sense, Shape, Vec2,
    ecolor::Hsva,
    text::{LayoutJob, TextFormat},
};

use crate::profile::{NickEffect, NickFont, Profile};

pub(super) use super::profile_decor::{avatar_frame, badges, nameplate};
use super::{emotes, style::palette};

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
    let has_icon = !profile.tag.emote.is_empty();
    let tag_font = FontId::proportional(size * 0.75);
    let tag_text = (has_icon || !profile.tag.text.is_empty()).then(|| {
        // Two en spaces reserve the image's width without requiring an emoji glyph.
        let icon = if has_icon { "\u{2002}\u{2002}" } else { "" };
        format!("\u{2002}{icon}{}\u{2002}", profile.tag.text)
    });
    let visible_nick = tag_text.as_ref().map_or(Cow::Borrowed(nick), |tag| {
        let width = ui.fonts(|fonts| {
            fonts
                .layout_no_wrap(tag.clone(), tag_font.clone(), base)
                .size()
                .x
        });
        let available =
            (ui.available_width() - width - tag.chars().count() as f32 * 0.4 - 7.0).max(0.0);
        fit_nick(ui, nick, &font_id, available)
    });
    let nick = visible_nick.as_ref();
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
    let tag_section = tag_text.map(|tag| {
        let section = job.sections.len() as u32;
        job.append(
            &tag,
            4.0,
            TextFormat {
                font_id: tag_font,
                color: colors.text,
                extra_letter_spacing: 0.4,
                ..Default::default()
            },
        );
        section
    });
    job.append(
        suffix,
        0.0,
        TextFormat::simple(FontId::proportional(size), colors.text),
    );
    job.wrap.max_width = ui.available_width().max(0.0);
    job.wrap.max_rows = 1;
    let glow_galley = glow_job.map(|mut glow| {
        glow.wrap = job.wrap.clone();
        ui.fonts(|fonts| fonts.layout_job(glow))
    });
    let galley = ui.fonts(|fonts| fonts.layout_job(job));

    let tag_background = tag_section.map(|_| ui.painter().add(Shape::Noop));
    let glow = glow_galley.as_ref().map(|_| ui.painter().add(Shape::Noop));
    let response = ui.add(
        egui::Label::new(galley.clone())
            .selectable(false)
            .sense(sense),
    );
    if let (Some(section), Some(background), Some(row)) =
        (tag_section, tag_background, galley.rows.first())
    {
        let mut tag_glyphs = row
            .glyphs
            .iter()
            .filter(|glyph| glyph.section_index == section);
        if let Some(first) = tag_glyphs.next() {
            let last = tag_glyphs.last().unwrap_or(first);
            let width = (last.max_x() - first.pos.x).max(0.0);
            let y = response.rect.center().y;
            let height = (size * 0.91).max(13.0);
            let start = response.rect.left() + first.pos.x;
            let tag =
                Rect::from_center_size(Pos2::new(start + width / 2.0, y), Vec2::new(width, height));
            ui.painter().set(
                background,
                Shape::rect_filled(tag, 4.0, mix(colors.surface, colors.accent, 0.16)),
            );
            if has_icon && width >= 12.0 {
                let size = (height - 2.5).max(10.0);
                let icon = Rect::from_center_size(
                    Pos2::new(start + size * 0.5 + 2.2, y),
                    Vec2::splat(size),
                );
                emotes::paint(ui, &profile.tag.emote, icon);
            }
        }
    }
    if let (Some(glow_galley), Some(glow)) = (glow_galley, glow) {
        let [r, g, b, _] = base.to_array();
        let color = Color32::from_rgba_unmultiplied(r, g, b, 29);
        let outline = (0..8)
            .map(|i| {
                let angle = TAU * i as f32 / 8.0;
                Shape::galley_with_override_text_color(
                    response.rect.min + Vec2::angled(angle),
                    glow_galley.clone(),
                    color,
                )
            })
            .collect();
        ui.painter().set(glow, Shape::Vec(outline));
    }
    response
}

fn fit_nick<'a>(ui: &egui::Ui, nick: &'a str, font: &FontId, available: f32) -> Cow<'a, str> {
    ui.fonts(|fonts| {
        if fonts
            .layout_no_wrap(nick.to_owned(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= available
        {
            return Cow::Borrowed(nick);
        }
        let mut width = fonts.glyph_width(font, '…');
        let end = nick
            .grapheme_indices(true)
            .find_map(|(offset, part)| {
                width += part
                    .chars()
                    .map(|ch| fonts.glyph_width(font, ch))
                    .sum::<f32>();
                (width > available).then_some(offset)
            })
            .unwrap_or(nick.len());
        Cow::Owned(format!("{}…", &nick[..end]))
    })
}

fn animated_time(ui: &egui::Ui) -> f32 {
    ui.ctx().request_repaint_after(Duration::from_millis(40));
    ui.input(|input| input.time) as f32
}

fn rainbow(hue: f32) -> Color32 {
    Hsva::new(hue.rem_euclid(1.0), 0.65, 1.0, 1.0).into()
}

pub(super) fn mix(first: Color32, last: Color32, t: f32) -> Color32 {
    let blend = |a, b| (f32::from(a) * (1.0 - t) + f32::from(b) * t).round() as u8;
    Color32::from_rgb(
        blend(first.r(), last.r()),
        blend(first.g(), last.g()),
        blend(first.b(), last.b()),
    )
}
