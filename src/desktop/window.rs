use eframe::egui;

pub(super) fn corners(ctx: &egui::Context) -> u8 {
    ctx.input(|input| {
        let viewport = input.viewport();
        if viewport.maximized == Some(true) || viewport.fullscreen == Some(true) {
            0
        } else {
            10
        }
    })
}

#[cfg(windows)]
#[derive(Default)]
pub(super) struct NativeCorners {
    applied: Option<(i32, i32, i32)>,
}

#[cfg(windows)]
impl NativeCorners {
    pub fn update(&mut self, frame: &eframe::Frame, _: &egui::Context, radius: u8) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use std::ptr::null_mut;
        use windows_sys::Win32::{
            Foundation::{HWND, RECT},
            Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn},
            UI::{
                HiDpi::GetDpiForWindow,
                WindowsAndMessaging::{GetWindowRect, IsIconic},
            },
        };

        let Ok(handle) = frame.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let window = handle.hwnd.get() as HWND;
        let mut rect = RECT::default();
        // The raw handle is valid for the lifetime of the borrowed eframe frame.
        unsafe {
            if IsIconic(window) != 0 || GetWindowRect(window, &mut rect) == 0 {
                return;
            }
            let width = rect.right - rect.left;
            let height = rect.bottom - rect.top;
            let diameter = (u32::from(radius) * 2 * GetDpiForWindow(window).max(96) / 96) as i32;
            let bounds = if diameter == 0 {
                (0, 0, 0)
            } else {
                (width, height, diameter)
            };
            if self.applied == Some(bounds) {
                return;
            }
            let region = if diameter == 0 {
                null_mut()
            } else {
                if width <= 0 || height <= 0 {
                    return;
                }
                let region = CreateRoundRectRgn(0, 0, width + 1, height + 1, diameter, diameter);
                if region.is_null() {
                    return;
                }
                region
            };
            // Windows owns the region only after SetWindowRgn succeeds.
            if SetWindowRgn(window, region, 1) != 0 {
                self.applied = Some(bounds);
            } else if !region.is_null() {
                DeleteObject(region);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(super) struct NativeCorners {
    connection: Option<x11rb::rust_connection::RustConnection>,
    applied: Option<(u32, u16, u16, u16)>,
    unavailable: bool,
}

#[cfg(target_os = "linux")]
impl NativeCorners {
    pub fn update(&mut self, frame: &eframe::Frame, ctx: &egui::Context, radius: u8) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use x11rb::connection::{Connection, RequestConnection};
        use x11rb::protocol::{
            shape::{self, ConnectionExt as _, SK, SO},
            xproto::{ClipOrdering, Rectangle},
        };

        if self.unavailable {
            return;
        }
        let Ok(handle) = frame.window_handle() else {
            return;
        };
        let window = match handle.as_raw() {
            RawWindowHandle::Xlib(handle) => handle.window as u32,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return,
        };
        let scale = ctx.pixels_per_point();
        let size = ctx.screen_rect().size() * scale;
        let width = (size.x.round() as u16).min(i16::MAX as u16);
        let height = (size.y.round() as u16).min(i16::MAX as u16);
        let radius = (f32::from(radius) * scale).round() as u16;
        let radius = radius.min(width / 2).min(height / 2);
        if width == 0 || height == 0 {
            return;
        }
        let bounds = if radius == 0 {
            (window, 0, 0, 0)
        } else {
            (window, width, height, radius)
        };
        if self.applied == Some(bounds) {
            return;
        }
        if self.connection.is_none() {
            let Ok((connection, _)) = x11rb::connect(None) else {
                self.unavailable = true;
                return;
            };
            if !matches!(
                connection.extension_information(shape::X11_EXTENSION_NAME),
                Ok(Some(_))
            ) {
                self.unavailable = true;
                return;
            }
            self.connection = Some(connection);
        }
        let Some(connection) = &self.connection else {
            return;
        };
        let result = if radius == 0 {
            connection.shape_mask(SO::SET, SK::BOUNDING, window, 0, 0, x11rb::NONE)
        } else {
            let mut outline = Vec::with_capacity(usize::from(radius) * 2 + 1);
            for row in 0..radius {
                let r = f32::from(radius);
                let dy = r - f32::from(row) - 0.5;
                let inset = (r - (r * r - dy * dy).sqrt()).round() as u16;
                outline.push(Rectangle {
                    x: inset as i16,
                    y: row as i16,
                    width: width - 2 * inset,
                    height: 1,
                });
                outline.push(Rectangle {
                    y: (height - row - 1) as i16,
                    ..outline[outline.len() - 1]
                });
            }
            outline.push(Rectangle {
                x: 0,
                y: radius as i16,
                width,
                height: height - 2 * radius,
            });
            connection.shape_rectangles(
                SO::SET,
                SK::BOUNDING,
                ClipOrdering::UNSORTED,
                window,
                0,
                0,
                &outline,
            )
        };
        if result.and_then(|_| connection.flush()).is_ok() {
            self.applied = Some(bounds);
        }
    }
}

pub(super) fn control(
    ui: &mut egui::Ui,
    style: crate::preferences::WindowButtons,
    glyph: super::style::Icon,
    label: &str,
    color: egui::Color32,
) -> egui::Response {
    use super::style::{Icon, palette};
    use crate::preferences::WindowButtons;
    if style == WindowButtons::Janjinha {
        return super::style::icon(ui, glyph, label, false);
    }
    let mac = style == WindowButtons::Mac;
    let size = if mac {
        egui::vec2(21.0, 29.0)
    } else {
        egui::vec2(42.0, 30.0)
    };
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let colors = palette(ui.ctx());
    if mac {
        ui.painter().circle_filled(rect.center(), 6.8, color);
    } else if response.hovered() {
        let fill = if matches!(glyph, Icon::Close) {
            egui::Color32::from_rgb(196, 43, 53)
        } else {
            colors.surface
        };
        ui.painter().rect_filled(rect, 2, fill);
    }
    if !mac || response.hovered() {
        let ink = if mac {
            egui::Color32::from_black_alpha(170)
        } else if response.hovered() && matches!(glyph, Icon::Close) {
            egui::Color32::WHITE
        } else {
            colors.text
        };
        super::icons::paint(
            ui,
            egui::Rect::from_center_size(
                rect.center(),
                egui::Vec2::splat(if mac { 9.0 } else { 14.0 }),
            ),
            glyph,
            ink,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), label)
    });
    response.on_hover_text(label)
}
