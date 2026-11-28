use std::{
    f32::consts::FRAC_PI_2,
    sync::{Arc, Mutex},
};

use eframe::egui::{
    self, Color32, Mesh, Pos2, Rect, Shape, Stroke, TextureHandle, Vec2, epaint::Vertex,
};

use crate::profile::Nameplate;

use super::{avatar::ImageCache, profile_motion, profile_ui::mix, style::palette};

include!(concat!(env!("OUT_DIR"), "/nameplate_overlays.rs"));

fn plate_asset(plate: Nameplate) -> Option<(&'static str, &'static [u8])> {
    Some(match plate {
        Nameplate::Aurora => (
            "aurora",
            include_bytes!("../../assets/nameplates/aurora.webp"),
        ),
        Nameplate::Ember => (
            "ember",
            include_bytes!("../../assets/nameplates/ember.webp"),
        ),
        Nameplate::Orbit => (
            "orbit",
            include_bytes!("../../assets/nameplates/orbit.webp"),
        ),
        Nameplate::Paws => ("paws", include_bytes!("../../assets/nameplates/paws.webp")),
        Nameplate::Nebula => (
            "nebula",
            include_bytes!("../../assets/nameplates/nebula.webp"),
        ),
        Nameplate::Digital => (
            "digital",
            include_bytes!("../../assets/nameplates/digital.webp"),
        ),
        Nameplate::Ravens => (
            "ravens",
            include_bytes!("../../assets/nameplates/ravens.webp"),
        ),
        _ => return None,
    })
}

fn texture(ctx: &egui::Context, name: &'static str, bytes: &[u8]) -> Option<TextureHandle> {
    let id = egui::Id::new(("identity-art", name));
    let cached = ctx.data(|data| data.get_temp::<Option<TextureHandle>>(id));
    if let Some(cached) = cached {
        return cached;
    }
    let texture = image::load_from_memory(bytes).ok().map(|decoded| {
        let rgba = decoded.into_rgba8();
        let pixels = egui::ColorImage::from_rgba_unmultiplied(
            [rgba.width() as usize, rgba.height() as usize],
            rgba.as_raw(),
        );
        ctx.load_texture(name, pixels, egui::TextureOptions::LINEAR)
    });
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

pub(super) fn nameplate_content(rect: Rect, plate: Nameplate) -> Rect {
    let mut content = rect.shrink2(egui::vec2(9.0, 3.0));
    if plate != Nameplate::Default {
        content.max.x = rect.right() - rect.width() * 0.32;
    }
    content
}

pub(super) fn nameplate(ui: &egui::Ui, rect: Rect, plate: Nameplate, hovered: bool) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let colors = palette(ui.ctx());
    let p = ui.painter();
    let outline = if hovered {
        colors.accent
    } else {
        colors.border
    };
    if plate == Nameplate::Default {
        p.rect_filled(
            rect,
            11.0,
            if hovered {
                colors.surface
            } else {
                colors.mantle
            },
        );
    } else {
        p.rect_filled(rect, 11.0, Color32::from_rgb(20, 20, 31));
        let inside = rect.shrink(1.0);
        let art = illustration_rect(inside);
        if let Some((name, bytes)) = plate_asset(plate) {
            if let Some(bg) = texture(ui.ctx(), name, bytes) {
                cover(p, inside, 10.0, bg.id(), bg.size(), 1.0);
            }
            contrast(p, inside);
            if let Some(bytes) = overlay(name) {
                paint_overlay(ui, art, name, bytes);
            }
        } else if plate == Nameplate::Brazil {
            p.rect_filled(
                inside,
                10.0,
                mix(colors.crust, Color32::from_rgb(10, 75, 58), 0.45),
            );
            contrast(p, inside);
            profile_motion::brazil(ui, &p.with_clip_rect(art), inside);
            if let Some(bytes) = overlay("brazil") {
                paint_overlay(ui, art, "brazil", bytes);
            }
        }
    }
    p.rect_stroke(
        rect,
        11.0,
        Stroke::new(1.0_f32, outline),
        egui::StrokeKind::Inside,
    );
}

fn illustration_rect(rect: Rect) -> Rect {
    Rect::from_min_max(
        egui::pos2(rect.right() - rect.width() * 0.35, rect.top() + 2.0),
        rect.right_bottom() - Vec2::splat(2.0),
    )
}

fn paint_overlay(ui: &egui::Ui, rect: Rect, name: &str, bytes: &[u8]) {
    let id = egui::Id::new(("nameplate-animation", name));
    let cache = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<ImageCache>>>(id)
            .clone()
    });
    if let Ok(mut cache) = cache.lock()
        && let Some(texture) = cache.texture(ui, Some(bytes))
        && let Some(size) = cache.current_size()
    {
        let area = contain(rect, size);
        cover(ui.painter(), area, 5.0, texture, size, 0.5);
    }
}

fn contrast(p: &egui::Painter, rect: Rect) {
    let mut mesh = Mesh::default();
    let points = rounded_outline(rect, 10.0);
    let alpha = |pos: Pos2| {
        let ratio = (pos.x - rect.left()) / rect.width();
        Color32::from_black_alpha((75.0 * (1.0 - ratio / 0.73).clamp(0.0, 1.0)) as u8)
    };
    mesh.colored_vertex(rect.center(), alpha(rect.center()));
    for point in points {
        mesh.colored_vertex(point, alpha(point));
    }
    seal(&mut mesh);
    p.add(Shape::mesh(mesh));
}

pub(super) fn cover(
    p: &egui::Painter,
    rect: Rect,
    radius: f32,
    texture: egui::TextureId,
    size: [usize; 2],
    focus_x: f32,
) {
    let [width, height] = size;
    let aspect = width as f32 / height as f32;
    let want = rect.width() / rect.height();
    let uv_size = Vec2::new((want / aspect).min(1.0), (aspect / want).min(1.0));
    let uv_min = Vec2::new((1.0 - uv_size.x) * focus_x, (1.0 - uv_size.y) * 0.5);
    let mut mesh = Mesh::with_texture(texture);
    let points = rounded_outline(rect, radius);
    for pos in std::iter::once(rect.center()).chain(points) {
        let uv = uv_min + (pos - rect.min) / rect.size() * uv_size;
        mesh.vertices.push(Vertex {
            pos,
            uv: egui::pos2(uv.x, uv.y),
            color: Color32::WHITE,
        });
    }
    seal(&mut mesh);
    p.add(Shape::mesh(mesh));
}

fn rounded_outline(rect: Rect, radius: f32) -> impl Iterator<Item = Pos2> {
    let r = radius.min(rect.size().min_elem() * 0.5);
    [
        (rect.right_top() + egui::vec2(-r, r), 3.0),
        (rect.right_bottom() - Vec2::splat(r), 0.0),
        (rect.left_bottom() + egui::vec2(r, -r), 1.0),
        (rect.left_top() + Vec2::splat(r), 2.0),
    ]
    .into_iter()
    .flat_map(move |(origin, quadrant)| {
        (0..=6)
            .map(move |step| origin + Vec2::angled((quadrant + step as f32 / 6.0) * FRAC_PI_2) * r)
    })
}

fn seal(mesh: &mut Mesh) {
    let last = mesh.vertices.len() as u32 - 1;
    for i in 1..last {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh.add_triangle(0, last, 1);
}

fn contain(rect: Rect, [width, height]: [usize; 2]) -> Rect {
    let native = egui::vec2(width as f32, height as f32);
    Rect::from_center_size(rect.center(), native * (rect.size() / native).min_elem())
}

pub(super) fn fire_frame(ui: &egui::Ui, rect: Rect) {
    if let Some(fire) = texture(
        ui.ctx(),
        "frame-fire",
        include_bytes!("../../assets/frames/frame_fire.png"),
    ) {
        cover(ui.painter(), rect, 0.0, fire.id(), fire.size(), 0.5);
    }
}

pub(super) fn fire_aperture(rect: Rect) -> Rect {
    // Match the opening of the cropped frame artwork.
    Rect::from_center_size(
        rect.center() + egui::vec2(0.0, rect.height() * 0.012),
        rect.size() * 0.644,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{AvatarFrame, Profile, ProfileTag};

    #[test]
    fn supplied_backgrounds_and_fire_frame_decode() {
        let art = Nameplate::ALL
            .iter()
            .filter_map(|&plate| plate_asset(plate));
        assert_eq!(art.clone().count(), 7);
        for (name, bytes) in art {
            let image =
                image::load_from_memory(bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
            let aspect = image.width() as f32 / image.height() as f32;
            assert!((3.9..4.3).contains(&aspect), "{name}: {aspect}");
        }
        let frame = image::load_from_memory(include_bytes!("../../assets/frames/frame_fire.png"))
            .unwrap()
            .into_rgba8();
        assert_eq!(frame.width(), frame.height());
        assert_eq!(frame.get_pixel(0, 0)[3], 0);
        assert_eq!(frame.get_pixel(frame.width() / 2, frame.height() / 2)[3], 0);
        assert!(frame.pixels().any(|pixel| pixel[3] > 248));
    }

    #[test]
    fn identity_keeps_long_name_and_tag_outside_the_illustration() {
        let ctx = egui::Context::default();
        let profile = Profile {
            nameplate: Nameplate::Paws,
            avatar_frame: AvatarFrame::Fire,
            tag: ProfileTag {
                text: "TESTE".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut cache = ImageCache::default();
        let mut plate_rect = Rect::NOTHING;
        let mut label_rect = Rect::NOTHING;
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(296.0, 52.0), egui::Sense::hover());
                let (avatar, label) = super::super::profile_ui::identity(
                    ui,
                    rect,
                    &profile,
                    "Participante com um nome longo",
                    None,
                    &mut cache,
                    43.0,
                );
                assert!(avatar.rect.right() < label.rect.left());
                plate_rect = rect;
                label_rect = label.rect;
            });
        });
        assert!(nameplate_content(plate_rect, profile.nameplate).contains_rect(label_rect));
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, Shape::Text(text) if text.galley.text() == "TESTE")
        }));
        assert!(
            output
                .textures_delta
                .set
                .iter()
                .any(|(_, image)| image.image.size()[0] > 1000)
        );
    }
}
