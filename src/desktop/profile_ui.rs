use std::{borrow::Cow, f32::consts::TAU, sync::Arc, time::Duration};

use unicode_segmentation::UnicodeSegmentation;

use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Sense, Shape, Vec2,
    ecolor::Hsva,
    text::{LayoutJob, TextFormat},
};

use crate::profile::{NickEffect, NickFont, Profile};

use super::avatar::{self, ImageCache};
pub(super) use super::identity_art::{nameplate, nameplate_content};
pub(super) use super::profile_decor::{SpecialBadges, avatar_frame, badges};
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
        (
            "comic",
            &include_bytes!("../../assets/fonts/Bangers-Regular.ttf")[..],
        ),
        (
            "bubbly",
            &include_bytes!("../../assets/fonts/BubblegumSans-Regular.ttf")[..],
        ),
        (
            "gothic",
            &include_bytes!("../../assets/fonts/PirataOne-Regular.ttf")[..],
        ),
        (
            "arcade",
            &include_bytes!("../../assets/fonts/Silkscreen-Regular.ttf")[..],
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
        NickFont::Comic => FontFamily::Name("comic".into()),
        NickFont::Bubbly => FontFamily::Name("bubbly".into()),
        NickFont::Gothic => FontFamily::Name("gothic".into()),
        NickFont::Arcade => FontFamily::Name("arcade".into()),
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
    draw_nick(ui, profile, nick, suffix, size, sense, false)
}

pub(super) fn plate_nick(
    ui: &mut egui::Ui,
    profile: &Profile,
    nick: &str,
    suffix: &str,
    size: f32,
    sense: Sense,
) -> egui::Response {
    draw_nick(
        ui,
        profile,
        nick,
        suffix,
        size,
        sense,
        profile.nameplate != crate::profile::Nameplate::Default,
    )
}

fn draw_nick(
    ui: &mut egui::Ui,
    profile: &Profile,
    nick: &str,
    suffix: &str,
    size: f32,
    sense: Sense,
    over_art: bool,
) -> egui::Response {
    let colors = palette(ui.ctx());
    let ivory = Color32::from_rgb(255, 247, 232);
    let foreground = if over_art { ivory } else { colors.text };
    let readable = |tint| {
        if over_art {
            mix(tint, ivory, 0.63)
        } else {
            tint
        }
    };
    let base = profile
        .color
        .map_or(foreground, |[r, g, b]| readable(Color32::from_rgb(r, g, b)));
    let secondary = if over_art {
        Color32::from_rgb(221, 212, 209)
    } else {
        colors.subtext
    };
    let effect = profile.effect;
    let time = match effect {
        NickEffect::Prismatic | NickEffect::Gummy => animated_time(ui),
        NickEffect::Neon => ui.input(|input| input.time as f32),
        _ => 0.0,
    };
    let dip = if effect == NickEffect::Neon {
        neon_dip(ui, time)
    } else {
        0.0
    };
    let font_size = match profile.font {
        NickFont::Pixel => size * 0.80,
        NickFont::Handwritten => size * 1.20,
        _ => size,
    };
    let font = FontId::new(font_size, family(profile.font));
    let tiny = FontId::proportional(size * 0.75);
    let available = ui.available_width().max(0.0);
    let ctx = ui.ctx().clone();
    let plain = |value: &str, font: FontId, tint| {
        ctx.fonts(|fonts| fonts.layout_no_wrap(value.to_owned(), font, tint))
    };
    let has_icon = !profile.tag.emote.is_empty();
    let has_tag = has_icon || !profile.tag.text.is_empty();
    let tag_text = plain(&profile.tag.text, tiny, foreground);
    let tag_height = (size * 0.91).max(14.0);
    let icon_width = if has_icon { tag_height - 2.5 } else { 0.0 };
    let tag_width = if has_tag {
        10.0 + icon_width
            + if has_icon && !profile.tag.text.is_empty() {
                3.0
            } else {
                0.0
            }
            + tag_text.size().x
    } else {
        0.0
    };
    let show_tag = has_tag && tag_width + 5.0 <= available;
    let tag_space = if show_tag { tag_width + 5.0 } else { 0.0 };
    let title = FontId::proportional(size);
    let title_width = plain(suffix, title.clone(), colors.text).size().x;
    let title_budget = title_width.min((available - tag_space).max(0.0) * 0.46);
    let (title_width, title_space) = if title_budget >= size * 1.25 {
        (title_budget, title_budget + 5.0)
    } else {
        (0.0, 0.0)
    };
    let nick_budget = (available - tag_space - title_space).max(0.0);
    let show_nick = fit_nick(ui, nick, &font, nick_budget);
    let reserved = plain(show_nick.as_ref(), font.clone(), base)
        .size()
        .x
        .min(nick_budget);
    let mut job = LayoutJob::default();
    if matches!(effect, NickEffect::Prismatic | NickEffect::Gradient) {
        let count = show_nick.chars().count().saturating_sub(1).max(1) as f32;
        let gradient_end =
            Color32::from(Hsva::new((Hsva::from(base).h + 0.31) % 1.0, 0.63, 1.0, 1.0));
        for (i, ch) in show_nick.chars().enumerate() {
            let pos = i as f32 / count;
            let color = if effect == NickEffect::Prismatic {
                readable(prism(profile.prism_colors, time * 0.40 + pos * 0.78))
            } else {
                readable(mix(
                    profile
                        .color
                        .map_or(Color32::from_rgb(255, 150, 200), |_| base),
                    gradient_end,
                    pos,
                ))
            };
            job.append(
                ch.encode_utf8(&mut [0; 4]),
                0.0,
                TextFormat::simple(font.clone(), color),
            );
        }
    } else {
        let face = if effect == NickEffect::Neon {
            mix(base, Color32::WHITE, 0.23 - dip * 0.065)
        } else {
            base
        };
        job.append(
            show_nick.as_ref(),
            0.0,
            TextFormat::simple(font.clone(), face),
        );
    }
    job.wrap.max_width = nick_budget;
    job.wrap.max_rows = 1;
    let galley = ui.fonts(|fonts| fonts.layout_job(job));
    let suffix = if title_width > 0.0 {
        let visible = fit_nick(ui, suffix.trim_start(), &title, title_width);
        Some(plain(visible.as_ref(), title, secondary))
    } else {
        None
    };
    let height = (font_size * 1.31).max(tag_height).max(15.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new((reserved + tag_space + title_space).min(available), height),
        sense,
    );
    let p = ui
        .painter()
        .with_clip_rect(rect.expand2(Vec2::new(0.0, 2.0)));
    let mid = rect.center().y;
    let origin = Pos2::new(rect.left(), mid - galley.size().y * 0.5);
    if effect == NickEffect::Gummy {
        let mut x = origin.x;
        for (index, grapheme) in show_nick.graphemes(true).enumerate() {
            let wave = (time * 4.3 - index as f32 * 0.63).sin();
            let pulse = wave * 0.075;
            let mut glyph_font = font.clone();
            glyph_font.size = ((font_size * (1.0 + pulse)) * 4.0).round() / 4.0;
            let width = plain(grapheme, font.clone(), base).size().x;
            let glyph = plain(grapheme, glyph_font, base);
            p.galley(
                Pos2::new(
                    x + (width - glyph.size().x) * 0.5,
                    mid - glyph.size().y * 0.5 - wave * 1.35,
                ),
                glyph,
                base,
            );
            x += width;
        }
    } else {
        if effect == NickEffect::Neon {
            let [r, g, b, _] = base.to_array();
            let glow = Color32::from_rgba_unmultiplied(r, g, b, (13.0 - dip * 5.0) as u8);
            for step in 0..4 {
                let offset = Vec2::angled(TAU * step as f32 / 4.0) * 0.92;
                p.add(Shape::galley_with_override_text_color(
                    origin + offset,
                    galley.clone(),
                    glow,
                ));
            }
        }
        p.galley(origin, galley, base);
    }
    if show_tag {
        let tag = Rect::from_center_size(
            Pos2::new(rect.left() + reserved + 5.0 + tag_width * 0.5, mid),
            Vec2::new(tag_width, tag_height),
        );
        let tag_fill = if over_art {
            Color32::from_black_alpha(150)
        } else {
            mix(colors.surface, colors.accent, 0.16)
        };
        p.rect_filled(tag, 5.0, tag_fill);
        let mut x = tag.left() + 5.0;
        if has_icon {
            let image = Rect::from_center_size(
                Pos2::new(x + icon_width * 0.5, mid),
                Vec2::splat(icon_width),
            );
            emotes::paint(ui, &profile.tag.emote, image);
            x += icon_width + 3.0;
        }
        p.galley(
            Pos2::new(x, mid - tag_text.size().y * 0.5),
            tag_text,
            foreground,
        );
    }
    if let Some(text) = suffix {
        let x = rect.left() + reserved + tag_space + 5.0;
        p.galley(Pos2::new(x, mid - text.size().y * 0.5), text, secondary);
    }
    response
}

fn prism(palette: Option<[[u8; 3]; 3]>, phase: f32) -> Color32 {
    let Some(colors) = palette else {
        return rainbow(phase);
    };
    let t = phase.rem_euclid(1.0) * 3.0;
    let sample = |index: usize| {
        let [r, g, b] = colors[index % 3];
        Color32::from_rgb(r, g, b)
    };
    mix(sample(t as usize), sample(t as usize + 1), t.fract())
}

fn neon_dip(ui: &egui::Ui, time: f32) -> f32 {
    let phase = time.rem_euclid(16.0);
    if phase < 0.38 {
        ui.ctx().request_repaint_after(Duration::from_millis(45));
        (1.0 - ((phase % 0.18) - 0.065).abs() / 0.065).clamp(0.0, 1.0)
    } else {
        ui.ctx()
            .request_repaint_after(Duration::from_secs_f32(16.0 - phase));
        0.0
    }
}

fn fit_nick<'a>(ui: &egui::Ui, nick: &'a str, font: &FontId, available: f32) -> Cow<'a, str> {
    if nick.is_empty() {
        return Cow::Borrowed("");
    }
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
        if width > available {
            return Cow::Borrowed("");
        }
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
    ui.ctx().request_repaint_after(Duration::from_millis(24));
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

pub(super) fn card_tints(profile: &Profile, colors: &super::style::Palette) -> [Color32; 2] {
    profile
        .card_colors
        .map_or([colors.background, colors.surface], |[body, hero]| {
            [
                mix(
                    colors.background,
                    Color32::from_rgb(body[0], body[1], body[2]),
                    0.57,
                ),
                mix(
                    colors.surface,
                    Color32::from_rgb(hero[0], hero[1], hero[2]),
                    0.76,
                ),
            ]
        })
}

pub(super) fn identity(
    ui: &mut egui::Ui,
    rect: Rect,
    profile: &Profile,
    name: &str,
    photo: Option<&[u8]>,
    cache: &mut ImageCache,
    size: f32,
) -> (egui::Response, egui::Response) {
    let panel = ui.interact(rect, ui.id().with("identity"), Sense::hover());
    nameplate(ui, rect, profile.nameplate, panel.hovered());
    let content = nameplate_content(rect, profile.nameplate);
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt("identity-content")
            .max_rect(content)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.set_clip_rect(ui.clip_rect().intersect(content));
    child.spacing_mut().item_spacing.x = 9.0;
    let picture = avatar::show(
        &mut child,
        photo,
        cache,
        size,
        profile.avatar_frame,
        Sense::click(),
    );
    let nick = plate_nick(
        &mut child,
        profile,
        name,
        "",
        (size * 0.37).clamp(14.0, 18.0),
        Sense::click(),
    );
    (picture, nick)
}
