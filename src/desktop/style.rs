use eframe::egui::{self, Color32, Pos2, Rect, RichText, Stroke, Vec2};

pub const ACCENT: Color32 = Color32::from_rgb(203, 166, 247);
pub const BACKGROUND: Color32 = Color32::from_rgb(30, 30, 46);
pub const SURFACE: Color32 = Color32::from_rgb(49, 50, 68);
pub const BORDER: Color32 = Color32::from_rgb(69, 71, 90);
pub const MANTLE: Color32 = Color32::from_rgb(24, 24, 37);
pub const CRUST: Color32 = Color32::from_rgb(17, 17, 27);
const TEXT: Color32 = Color32::from_rgb(205, 214, 244);
pub const SUBTEXT: Color32 = Color32::from_rgb(166, 173, 200);
const BLUE: Color32 = Color32::from_rgb(137, 180, 250);
const RED: Color32 = Color32::from_rgb(243, 139, 168);
const YELLOW: Color32 = Color32::from_rgb(249, 226, 175);

pub fn install(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = BACKGROUND;
    visuals.window_corner_radius = egui::CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.extreme_bg_color = CRUST;
    visuals.faint_bg_color = MANTLE;
    visuals.code_bg_color = CRUST;
    visuals.hyperlink_color = BLUE;
    visuals.warn_fg_color = YELLOW;
    visuals.error_fg_color = RED;
    visuals.selection.bg_fill = BORDER;
    visuals.selection.stroke.color = ACCENT;
    for widgets in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widgets.fg_stroke.color = TEXT;
        widgets.bg_fill = SURFACE;
        widgets.weak_bg_fill = SURFACE;
        widgets.bg_stroke.color = BORDER;
    }
    visuals.widgets.hovered.weak_bg_fill = BORDER;
    visuals.widgets.active.weak_bg_fill = BORDER;
    visuals.widgets.active.fg_stroke.color = ACCENT;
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
    Join,
    Settings,
    Folder,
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
    if response.hovered() || highlighted {
        ui.painter().rect_filled(response.rect, 14.0, SURFACE);
    }
    let color = if highlighted { ACCENT } else { TEXT };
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
        Icon::Join => {
            outline(1.0, 2.0, 15.0, 13.0, 2.0);
            path(&[(7.0, 5.2), (11.7, 8.5), (7.0, 11.8), (7.0, 5.2)]);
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
        Icon::Folder => {
            path(&[
                (1.0, 14.5),
                (1.0, 3.0),
                (7.0, 3.0),
                (9.0, 5.5),
                (16.0, 5.5),
                (16.0, 14.5),
                (1.0, 14.5),
            ]);
            path(&[(1.0, 7.5), (16.0, 7.5)]);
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
