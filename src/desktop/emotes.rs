use eframe::egui::{self, Color32, Rect, Sense, Vec2};

use super::style::palette;

struct Emote {
    key: &'static str,
    name: &'static str,
    png: &'static [u8],
}

macro_rules! emotes {
    ($(($key:literal, $name:literal, $file:literal)),+ $(,)?) => {
        const EMOTES: &[Emote] = &[$(
            Emote { key: $key, name: $name, png: include_bytes!(concat!("../../assets/emotes/", $file, ".png")) }
        ),+];
    };
}

emotes!(
    ("★", "Estrela", "star"),
    ("♥", "Coração", "heart"),
    ("⚡", "Raio", "lightning"),
    ("☾", "Lua", "moon"),
    ("♫", "Música", "music"),
    ("♛", "Coroa", "crown"),
    ("☀", "Sol", "sun"),
    ("✿", "Flor", "flower"),
    ("☁", "Nuvem", "cloud"),
    ("♦", "Diamante", "diamond"),
    ("✦", "Brilho", "sparkle"),
    ("⚔", "Espadas", "swords"),
);

pub(super) fn paint(ui: &egui::Ui, key: &str, rect: Rect) {
    if let Some(emote) = EMOTES.iter().find(|emote| emote.key == key) {
        paint_emote(ui, emote, rect);
    }
}

fn paint_emote(ui: &egui::Ui, emote: &Emote, rect: Rect) {
    let ctx = ui.ctx();
    let id = egui::Id::new(("profile-tag-emote", emote.key));
    let cached = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id));
    let texture = if let Some(texture) = cached {
        texture
    } else {
        let Ok(image) = image::load_from_memory_with_format(emote.png, image::ImageFormat::Png)
        else {
            return;
        };
        let image = image.to_rgba8();
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            &image,
        );
        let texture = ctx.load_texture(emote.name, color_image, egui::TextureOptions::LINEAR);
        ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    };
    ui.painter().image(
        texture.id(),
        rect,
        Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

pub(super) fn picker(ui: &mut egui::Ui, selected: &mut String) {
    let selected_emote = EMOTES.iter().find(|emote| emote.key == selected.as_str());
    if let Some(emote) = selected_emote {
        let (rect, response) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
        paint_emote(ui, emote, rect.shrink(1.0));
        response.on_hover_text(emote.name);
    }
    egui::ComboBox::from_id_salt("profile-tag-emote")
        .selected_text(selected_emote.map_or("Emote", |emote| emote.name))
        .width(105.0)
        .show_ui(ui, |ui| {
            ui.set_width(225.0);
            if ui
                .selectable_label(selected.is_empty(), "Sem emote")
                .clicked()
            {
                selected.clear();
                ui.close_menu();
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::splat(4.0);
                let colors = palette(ui.ctx());
                for emote in EMOTES {
                    let (rect, response) =
                        ui.allocate_exact_size(Vec2::splat(32.0), Sense::click());
                    let active = selected.as_str() == emote.key || response.hovered();
                    ui.painter().rect_filled(
                        rect,
                        7.0,
                        if active {
                            colors.surface
                        } else {
                            colors.mantle
                        },
                    );
                    if selected.as_str() == emote.key {
                        ui.painter().rect_stroke(
                            rect,
                            7.0,
                            egui::Stroke::new(1.0_f32, colors.accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                    paint_emote(ui, emote, rect.shrink(5.5));
                    if response.on_hover_text(emote.name).clicked() {
                        *selected = emote.key.to_owned();
                        ui.close_menu();
                    }
                }
            });
        });
}

#[cfg(test)]
mod tests {
    #[test]
    fn all_saved_emotes_have_color_art() {
        let keys: Vec<_> = super::EMOTES.iter().map(|emote| emote.key).collect();
        assert_eq!(keys, crate::profile::ProfileTag::EMOTES);
        for emote in super::EMOTES {
            let icon = image::load_from_memory_with_format(emote.png, image::ImageFormat::Png)
                .expect(emote.name)
                .to_rgba8();
            assert!(
                icon.pixels().any(|p| p[3] > 0 && p[0] != p[1]),
                "{}",
                emote.name
            );
        }
    }
}
