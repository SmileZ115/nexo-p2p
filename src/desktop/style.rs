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
    visuals.window_corner_radius = egui::CornerRadius::same(14);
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
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widgets.corner_radius = egui::CornerRadius::same(8);
        widgets.expansion = 0.0;
        widgets.fg_stroke.color = p.text;
        widgets.bg_fill = p.surface;
        widgets.weak_bg_fill = p.surface;
        widgets.bg_stroke = Stroke::new(1.0_f32, p.border);
    }
    visuals.widgets.hovered.weak_bg_fill = p.border;
    visuals.widgets.active.weak_bg_fill = p.border;
    visuals.widgets.active.fg_stroke.color = p.accent;
    visuals.widgets.hovered.bg_stroke.color = p.accent;
    visuals.widgets.active.bg_stroke.color = p.accent;
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(8);
    visuals.widgets.noninteractive.fg_stroke.color = p.text;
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
    style.spacing.item_spacing = Vec2::new(8.0, 7.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = 25.0;
    style.spacing.window_margin = egui::Margin::same(12);
    ctx.set_style(style);
}

#[derive(Clone, Copy)]
pub enum Icon {
    Broadcast,
    StopBroadcast,
    Settings,
    Participants,
    Back,
    Pip,
    Focus,
    Grid,
    Fullscreen,
    ExitFullscreen,
    Minimize,
    Restore,
    WindowMaximize,
    WindowRestore,
    Play,
    Send,
    Audio,
    Muted,
    Leave,
    Close,
}

pub fn icon(ui: &mut egui::Ui, shape: Icon, label: &str, highlighted: bool) -> egui::Response {
    control_icon(ui, shape, label, highlighted).on_hover_text(label)
}

pub fn control_icon(
    ui: &mut egui::Ui,
    shape: Icon,
    label: &str,
    highlighted: bool,
) -> egui::Response {
    let response = ui.add_sized(Vec2::splat(28.0), egui::Button::new("").frame(false));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let p = palette(ui.ctx());
    if response.hovered() || response.has_focus() || highlighted {
        if matches!(shape, Icon::Send) {
            ui.painter()
                .circle_filled(response.rect.center(), 13.0, p.surface);
        } else {
            ui.painter()
                .rect_filled(response.rect.shrink(1.0), 13.0, p.surface);
        }
    }
    let color = if matches!(shape, Icon::StopBroadcast) {
        p.red
    } else if highlighted {
        p.accent
    } else {
        p.text
    };
    paint(
        ui.painter(),
        Rect::from_center_size(response.rect.center(), Vec2::splat(16.0)),
        shape,
        color,
    );
    response
}

fn paint(painter: &egui::Painter, rect: Rect, icon: Icon, color: Color32) {
    let pos = |x: f32, y: f32| rect.left_top() + Vec2::new(x, y);
    let stroke = Stroke::new(1.4_f32, color);
    let path = |points: &[(f32, f32)]| {
        let points: Vec<Pos2> = points.iter().map(|&(x, y)| pos(x, y)).collect();
        painter.add(egui::Shape::line(points, stroke));
    };
    let curve = |points: [(f32, f32); 4]| {
        painter.add(egui::epaint::CubicBezierShape::from_points_stroke(
            points.map(|(x, y)| pos(x, y)),
            false,
            Color32::TRANSPARENT,
            stroke,
        ));
    };
    let outline = |x, y, width, height, radius| {
        painter.rect_stroke(
            Rect::from_min_size(pos(x, y), Vec2::new(width, height)),
            radius,
            stroke,
            egui::StrokeKind::Inside,
        );
    };
    match icon {
        Icon::Broadcast => {
            outline(0.5, 1.0, 15.0, 11.0, 2.0);
            path(&[(5.0, 15.0), (11.0, 15.0)]);
            path(&[(8.0, 12.0), (8.0, 15.0)]);
            painter.add(egui::Shape::convex_polygon(
                vec![pos(6.0, 3.8), pos(11.2, 6.5), pos(6.0, 9.2)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::StopBroadcast => {
            outline(0.5, 1.0, 15.0, 11.0, 2.0);
            path(&[(5.0, 15.0), (11.0, 15.0)]);
            path(&[(8.0, 12.0), (8.0, 15.0)]);
            path(&[(5.5, 4.0), (10.5, 9.0)]);
            path(&[(10.5, 4.0), (5.5, 9.0)]);
        }
        Icon::Settings => {
            let center = pos(8.0, 8.0);
            let mut gear = Vec::with_capacity(25);
            for tooth in 0..6 {
                for (offset, radius) in [(-0.42, 5.6), (-0.22, 7.0), (0.22, 7.0), (0.42, 5.6)] {
                    let angle = tooth as f32 * std::f32::consts::TAU / 6.0 + offset;
                    gear.push(center + Vec2::angled(angle) * radius);
                }
            }
            painter.add(egui::Shape::closed_line(gear, stroke));
            painter.circle_stroke(center, 2.35, stroke);
        }
        Icon::Pip => {
            outline(0.5, 2.0, 15.0, 12.0, 2.5);
            painter.rect_filled(
                Rect::from_min_size(pos(8.0, 8.0), Vec2::new(5.0, 3.6)),
                1.0,
                color,
            );
        }
        Icon::Focus | Icon::Fullscreen => {
            path(&[(1.0, 5.7), (1.0, 1.0), (5.7, 1.0)]);
            path(&[(10.3, 1.0), (15.0, 1.0), (15.0, 5.7)]);
            path(&[(1.0, 10.3), (1.0, 15.0), (5.7, 15.0)]);
            path(&[(10.3, 15.0), (15.0, 15.0), (15.0, 10.3)]);
            if matches!(icon, Icon::Focus) {
                outline(4.8, 4.8, 6.4, 6.4, 1.5);
            }
        }
        Icon::ExitFullscreen => {
            path(&[(1.0, 5.5), (5.5, 5.5), (5.5, 1.0)]);
            path(&[(10.5, 1.0), (10.5, 5.5), (15.0, 5.5)]);
            path(&[(1.0, 10.5), (5.5, 10.5), (5.5, 15.0)]);
            path(&[(10.5, 15.0), (10.5, 10.5), (15.0, 10.5)]);
        }
        Icon::Minimize => path(&[(3.0, 8.0), (13.0, 8.0)]),
        Icon::Restore => {
            outline(1.5, 3.0, 13.0, 10.0, 2.0);
            path(&[(6.0, 8.0), (8.0, 6.0), (10.0, 8.0)]);
        }
        Icon::Play => {
            painter.add(egui::Shape::convex_polygon(
                vec![pos(4.5, 2.5), pos(13.0, 8.0), pos(4.5, 13.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Send => {
            let tip = (13.9, 2.3);
            let fold = (6.2, 9.5);
            path(&[tip, (9.0, 15.0), fold, (0.9, 6.9), tip]);
            path(&[fold, tip]);
        }
        Icon::Back => {
            path(&[(7.3, 3.5), (2.8, 8.0), (7.3, 12.5)]);
            path(&[(2.8, 8.0), (13.4, 8.0)]);
        }
        Icon::Participants => {
            painter.circle_stroke(pos(6.0, 5.5), 2.35, stroke);
            painter.circle_stroke(pos(12.0, 6.3), 1.7, stroke);
            curve([(1.4, 13.5), (2.0, 8.7), (10.0, 8.7), (10.6, 13.5)]);
            curve([(10.1, 10.0), (12.5, 9.1), (14.6, 10.1), (15.0, 13.5)]);
        }
        Icon::WindowMaximize => outline(3.0, 3.0, 10.0, 10.0, 1.5),
        Icon::WindowRestore => {
            path(&[(6.0, 2.0), (13.0, 2.0), (14.0, 3.0), (14.0, 10.0)]);
            outline(2.0, 5.0, 9.0, 9.0, 1.5);
        }
        Icon::Grid => {
            for (x, y) in [(1.0, 1.0), (8.8, 1.0), (1.0, 8.8), (8.8, 8.8)] {
                outline(x, y, 6.2, 6.2, 1.5);
            }
        }
        Icon::Audio | Icon::Muted => {
            path(&[
                (1.0, 6.0),
                (3.6, 6.0),
                (7.5, 2.6),
                (7.5, 13.4),
                (3.6, 10.0),
                (1.0, 10.0),
                (1.0, 6.0),
            ]);
            if matches!(icon, Icon::Muted) {
                path(&[(10.7, 6.0), (14.7, 10.0)]);
                path(&[(14.7, 6.0), (10.7, 10.0)]);
            } else {
                curve([(10.0, 5.2), (11.8, 6.6), (11.8, 9.4), (10.0, 10.8)]);
                curve([(12.4, 2.9), (15.6, 5.4), (15.6, 10.6), (12.4, 13.1)]);
            }
        }
        Icon::Leave => {
            curve([(0.7, 8.0), (2.2, 5.8), (3.5, 4.7), (5.3, 4.1)]);
            curve([(0.7, 8.0), (3.2, 12.3), (7.8, 14.3), (11.5, 11.8)]);
            curve([(7.4, 3.2), (10.5, 3.0), (13.3, 4.5), (15.3, 8.0)]);
            curve([(15.3, 8.0), (14.9, 8.8), (14.2, 9.6), (13.7, 9.9)]);
            path(&[(1.3, 1.3), (14.7, 14.7)]);
        }
        Icon::Close => {
            path(&[(4.0, 4.0), (12.0, 12.0)]);
            path(&[(12.0, 4.0), (4.0, 12.0)]);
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
                ui.close_menu();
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
