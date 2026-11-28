use eframe::egui::{self, Color32, Rect, RichText, Stroke, Vec2};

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
            0xd1b2fb, 0x1a1828, 0x2c293f, 0x45405a, 0x211e32, 0x141221, 0xede6f9, 0xbbb2cc,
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
    style.spacing.interact_size.y = 30.0;
    style.spacing.slider_rail_height = 7.0;
    style.spacing.slider_width = 160.0;
    style.spacing.window_margin = egui::Margin::same(12);
    ctx.set_style(style);
}

pub use super::icons::Icon;

pub fn icon(ui: &mut egui::Ui, shape: Icon, label: &str, highlighted: bool) -> egui::Response {
    control_icon(ui, shape, label, highlighted).on_hover_text(label)
}

pub fn control_icon(
    ui: &mut egui::Ui,
    shape: Icon,
    label: &str,
    highlighted: bool,
) -> egui::Response {
    icon_button(ui, shape, label, highlighted, None)
}

pub(super) fn icon_tinted(
    ui: &mut egui::Ui,
    shape: Icon,
    label: &str,
    color: Color32,
) -> egui::Response {
    icon_button(ui, shape, label, false, Some(color)).on_hover_text(label)
}

fn icon_button(
    ui: &mut egui::Ui,
    shape: Icon,
    label: &str,
    highlighted: bool,
    color: Option<Color32>,
) -> egui::Response {
    let response = ui.add_sized(Vec2::splat(28.0), egui::Button::new("").frame(false));
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let p = palette(ui.ctx());
    if response.hovered() || response.has_focus() || highlighted {
        let fill = if highlighted {
            super::profile_ui::mix(p.surface, p.accent, 0.20)
        } else {
            p.surface
        };
        ui.painter()
            .rect_filled(response.rect.shrink(1.0), 9.0, fill);
    }
    let color = if matches!(shape, Icon::StopBroadcast) {
        p.red
    } else if highlighted || response.hovered() || response.has_focus() {
        p.accent
    } else {
        color.unwrap_or(p.text)
    };
    super::icons::paint(
        ui,
        Rect::from_center_size(response.rect.center(), Vec2::splat(18.0)),
        shape,
        color,
    );
    response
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
