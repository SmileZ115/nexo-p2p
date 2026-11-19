use eframe::egui::{self, Color32, Pos2, Rect, RichText, Stroke, Vec2};

use crate::preferences::Theme;

pub struct Palette {
    pub accent: Color32,
    pub background: Color32,
    pub surface: Color32,
    pub border: Color32,
    pub mantle: Color32,
    pub crust: Color32,
    pub text: Color32,
    pub subtext: Color32,
    pub primary_text: Color32,
    blue: Color32,
    red: Color32,
    yellow: Color32,
}

fn rgb(value: u32) -> Color32 {
    Color32::from_rgb((value >> 16) as u8, (value >> 8) as u8, value as u8)
}

pub fn palette(ctx: &egui::Context) -> Palette {
    colors(
        ctx.data(|data| data.get_temp::<Theme>(egui::Id::new("janjinha-theme")))
            .unwrap_or_default(),
    )
}

fn colors(theme: Theme) -> Palette {
    let values = match theme {
        Theme::Mocha => [
            0xcba6f7, 0x1e1e2e, 0x313244, 0x45475a, 0x181825, 0x11111b, 0xcdd6f4, 0xa6adc8,
            0x89b4fa, 0xf38ba8, 0xf9e2af,
        ],
        Theme::Latte => [
            0x7525cb, 0xeff1f5, 0xe6e9ef, 0xacb0be, 0xe6e9ef, 0xdce0e8, 0x3d4156, 0x5c5f77,
            0x1e66f5, 0xb51b42, 0x92500d,
        ],
        Theme::Frappe => [
            0xca9ee6, 0x303446, 0x414559, 0x51576d, 0x292c3c, 0x232634, 0xc6d0f5, 0xa5adce,
            0x8caaee, 0xe78284, 0xe5c890,
        ],
        Theme::Macchiato => [
            0xc6a0f6, 0x24273a, 0x363a4f, 0x494d64, 0x1e2030, 0x181926, 0xcad3f5, 0xa5adcb,
            0x8aadf4, 0xed8796, 0xeed49f,
        ],
        Theme::Graphite => [
            0x82d4c7, 0x1d2127, 0x2d333b, 0x444b56, 0x181b20, 0x12151a, 0xe6edf3, 0xa8b3bf,
            0x8ab4f8, 0xf698a4, 0xf0c477,
        ],
    };
    let [
        accent,
        background,
        surface,
        border,
        mantle,
        crust,
        text,
        subtext,
        blue,
        red,
        yellow,
    ] = values.map(rgb);
    Palette {
        accent,
        background,
        surface,
        border,
        mantle,
        crust,
        text,
        subtext,
        blue,
        red,
        yellow,
        primary_text: if theme == Theme::Latte {
            Color32::WHITE
        } else {
            crust
        },
    }
}

pub fn install(ctx: &egui::Context, theme: Theme) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::new("janjinha-theme"), theme));
    let p = colors(theme);
    let mut visuals = if theme == Theme::Latte {
        egui::Visuals::light()
    } else {
        egui::Visuals::dark()
    };
    visuals.panel_fill = p.background;
    visuals.window_fill = p.background;
    visuals.window_corner_radius = egui::CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0_f32, p.border);
    visuals.extreme_bg_color = p.crust;
    visuals.faint_bg_color = p.mantle;
    visuals.code_bg_color = p.crust;
    visuals.hyperlink_color = p.blue;
    visuals.warn_fg_color = p.yellow;
    visuals.error_fg_color = p.red;
    visuals.selection.bg_fill = p.border;
    visuals.selection.stroke.color = p.accent;
    for widgets in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widgets.fg_stroke.color = p.text;
        widgets.bg_fill = p.surface;
        widgets.weak_bg_fill = p.surface;
        widgets.bg_stroke.color = p.border;
    }
    visuals.widgets.hovered.weak_bg_fill = p.border;
    visuals.widgets.active.weak_bg_fill = p.border;
    visuals.widgets.active.fg_stroke.color = p.accent;
    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style
        .text_styles
        .get_mut(&egui::TextStyle::Body)
        .unwrap()
        .size = 14.0;
    style
        .text_styles
        .get_mut(&egui::TextStyle::Button)
        .unwrap()
        .size = 14.0;
    style
        .text_styles
        .get_mut(&egui::TextStyle::Heading)
        .unwrap()
        .size = 23.0;
    style.spacing.item_spacing.y = 6.0;
    style.spacing.window_margin = egui::Margin::same(12);
    ctx.set_style(style);
}

#[derive(Clone, Copy)]
pub enum Icon {
    Broadcast,
    Room,
    Settings,
    Quality,
    Pip,
    Focus,
    Grid,
    Fullscreen,
    Audio,
    Muted,
    Volume,
    Stats,
    Leave,
    Close,
}

pub fn icon(ui: &mut egui::Ui, shape: Icon, label: &str, highlighted: bool) -> egui::Response {
    let response = ui.add_sized(Vec2::splat(28.0), egui::Button::new("").frame(false));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let p = palette(ui.ctx());
    if response.hovered() || highlighted {
        ui.painter().rect_filled(response.rect, 14.0, p.surface);
    }
    let color = if highlighted { p.accent } else { p.text };
    paint(
        ui.painter(),
        Rect::from_center_size(response.rect.center(), Vec2::splat(17.0)),
        shape,
        color,
    );
    response.on_hover_text(label)
}

fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let pos = |x: f32, y: f32| rect.left_top() + Vec2::new(x, y);
    let stroke = Stroke::new(1.45_f32, color);
    let path = |points: &[(f32, f32)]| {
        let points: Vec<Pos2> = points.iter().map(|&(x, y)| pos(x, y)).collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    let outline = |x, y, w, h, r| {
        painter.rect_stroke(
            Rect::from_min_size(pos(x, y), Vec2::new(w, h)),
            r,
            stroke,
            egui::StrokeKind::Inside,
        );
    };
    match icon {
        Icon::Broadcast => {
            outline(1.0, 2.0, 15.0, 11.0, 2.0);
            path(&[(5.0, 16.0), (12.0, 16.0)]);
            path(&[(8.5, 13.0), (8.5, 15.8)]);
            painter.circle_filled(pos(8.5, 7.5), 2.25, color);
        }
        Icon::Room => {
            painter.circle_stroke(pos(6.0, 4.5), 2.6, stroke);
            painter.circle_stroke(pos(12.4, 5.3), 2.1, stroke);
            path(&[
                (1.0, 14.7),
                (1.5, 11.8),
                (3.5, 10.0),
                (8.5, 10.0),
                (10.5, 11.8),
                (11.0, 14.7),
            ]);
            path(&[(11.7, 10.4), (14.0, 10.4), (15.4, 12.0), (16.0, 14.7)]);
        }
        Icon::Settings => {
            painter.circle_stroke(pos(8.5, 8.5), 5.6, stroke);
            painter.circle_stroke(pos(8.5, 8.5), 2.2, stroke);
            for step in 0..8 {
                let angle = step as f32 * std::f32::consts::FRAC_PI_4;
                let radial = Vec2::new(angle.cos(), angle.sin());
                painter.line_segment(
                    [pos(8.5, 8.5) + radial * 5.6, pos(8.5, 8.5) + radial * 8.0],
                    stroke,
                );
            }
        }
        Icon::Quality => {
            path(&[(1.0, 12.0), (16.0, 12.0)]);
            path(&[(5.0, 5.0), (12.0, 5.0)]);
            path(&[(1.0, 7.0), (1.0, 3.0), (4.0, 3.0)]);
            path(&[(13.0, 3.0), (16.0, 3.0), (16.0, 7.0)]);
        }
        Icon::Pip => {
            outline(0.5, 2.5, 16.0, 12.0, 2.0);
            painter.rect_filled(
                Rect::from_min_size(pos(8.0, 8.0), Vec2::new(6.0, 4.0)),
                1.0,
                color,
            );
        }
        Icon::Focus | Icon::Fullscreen => {
            path(&[(1.0, 6.0), (1.0, 2.0), (6.0, 2.0)]);
            path(&[(11.0, 2.0), (16.0, 2.0), (16.0, 6.0)]);
            path(&[(1.0, 11.0), (1.0, 15.0), (6.0, 15.0)]);
            path(&[(11.0, 15.0), (16.0, 15.0), (16.0, 11.0)]);
            if matches!(icon, Icon::Focus) {
                outline(5.0, 5.0, 7.0, 7.0, 1.8);
            }
        }
        Icon::Grid => {
            for (x, y) in [(1.0, 1.0), (9.0, 1.0), (1.0, 9.0), (9.0, 9.0)] {
                outline(x, y, 7.0, 7.0, 1.3);
            }
        }
        Icon::Audio | Icon::Muted => {
            path(&[
                (1.0, 6.0),
                (4.5, 6.0),
                (8.0, 2.5),
                (8.0, 14.5),
                (4.5, 11.0),
                (1.0, 11.0),
                (1.0, 6.0),
            ]);
            if matches!(icon, Icon::Muted) {
                path(&[(11.0, 6.0), (16.0, 11.0)]);
                path(&[(16.0, 6.0), (11.0, 11.0)]);
            } else {
                path(&[(10.5, 5.0), (12.3, 8.5), (10.5, 12.0)]);
                path(&[(13.2, 3.0), (16.0, 8.5), (13.2, 14.0)]);
            }
        }
        Icon::Volume => {
            path(&[(1.0, 4.0), (16.0, 4.0)]);
            path(&[(1.0, 12.5), (16.0, 12.5)]);
            painter.circle_filled(pos(6.0, 4.0), 2.3, color);
            painter.circle_filled(pos(11.0, 12.5), 2.3, color);
        }
        Icon::Stats => {
            path(&[(1.0, 15.5), (16.0, 15.5)]);
            outline(2.0, 9.0, 3.0, 6.4, 0.6);
            outline(7.0, 6.0, 3.0, 9.4, 0.6);
            outline(12.0, 2.0, 3.0, 13.4, 0.6);
        }
        Icon::Leave => {
            path(&[
                (1.0, 8.5),
                (3.5, 5.0),
                (8.5, 3.0),
                (13.0, 5.0),
                (16.0, 8.5),
                (13.0, 12.0),
                (8.5, 14.0),
                (3.5, 12.0),
                (1.0, 8.5),
            ]);
            painter.circle_stroke(pos(8.5, 8.5), 2.4, stroke);
            path(&[(1.0, 1.0), (16.0, 16.0)]);
        }
        Icon::Close => {
            path(&[(4.0, 4.0), (13.0, 13.0)]);
            path(&[(13.0, 4.0), (4.0, 13.0)]);
        }
    }
}

pub fn popup(
    ui: &egui::Ui,
    anchor: &egui::Response,
    above: bool,
    content: impl FnOnce(&mut egui::Ui),
) {
    let id = anchor.id.with("popup");
    if anchor.clicked() {
        ui.memory_mut(|memory| memory.toggle_popup(id));
    }
    egui::popup::popup_above_or_below_widget(
        ui,
        id,
        anchor,
        if above {
            egui::AboveOrBelow::Above
        } else {
            egui::AboveOrBelow::Below
        },
        egui::popup::PopupCloseBehavior::CloseOnClickOutside,
        content,
    );
}

pub fn stats_header(ui: &mut egui::Ui, title: &str, copy: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon(ui, Icon::Close, "Fechar estatísticas", false).clicked() {
                ui.memory_mut(|memory| memory.close_popup());
            }
            if ui.button("Copiar").clicked() {
                ui.ctx().copy_text(copy.to_owned());
            }
        });
    });
}

pub fn bandwidth(value: Option<u32>) -> String {
    value.map_or_else(
        || "—".into(),
        |kbps| format!("{:.2} Mb/s", f64::from(kbps) / 1000.0),
    )
}
