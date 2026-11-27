use gst::prelude::*;
use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Test,
    Camera {
        key: u64,
    },
    #[cfg(windows)]
    Windows {
        handle: u64,
        window: bool,
    },
    #[cfg(target_os = "linux")]
    X11 {
        x: u32,
        y: u32,
    },
    #[cfg(target_os = "linux")]
    X11Window {
        xid: u32,
    },
    #[cfg(target_os = "linux")]
    Wayland,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Screen,
    Window,
    Camera,
}

impl Kind {
    pub fn available(camera: bool) -> &'static [Self] {
        if camera {
            &[Self::Screen, Self::Window, Self::Camera]
        } else {
            &[Self::Screen, Self::Window]
        }
    }

    pub fn action(self) -> &'static str {
        match self {
            Self::Screen => "Transmitir tela inteira",
            Self::Window => "Transmitir aplicativo",
            Self::Camera => "Transmitir webcam",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Screen => "Tela",
            Self::Window => "Aplicativo",
            Self::Camera => "Webcam",
        }
    }
}

impl Target {
    pub fn supports(self, kind: Kind) -> bool {
        match self {
            Self::Test => true,
            Self::Camera { .. } => kind == Kind::Camera,
            #[cfg(windows)]
            Self::Windows { window, .. } => {
                kind == if window { Kind::Window } else { Kind::Screen }
            }
            #[cfg(target_os = "linux")]
            Self::X11 { .. } => kind == Kind::Screen,
            #[cfg(target_os = "linux")]
            Self::X11Window { .. } => kind == Kind::Window,
            #[cfg(target_os = "linux")]
            Self::Wayland => kind != Kind::Camera,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Test => "teste",
            Self::Camera { .. } => "Webcam",
            #[cfg(windows)]
            Self::Windows { window: true, .. } => "Windows · Janela",
            #[cfg(windows)]
            Self::Windows { .. } => "Windows · DXGI",
            #[cfg(target_os = "linux")]
            Self::X11 { .. } | Self::X11Window { .. } => "Linux · X11",
            #[cfg(target_os = "linux")]
            Self::Wayland => "Linux · Wayland/PipeWire",
        }
    }

    #[cfg(target_os = "linux")]
    pub fn uses_picker(self) -> bool {
        matches!(self, Self::Wayland)
    }
}

#[derive(Clone, Serialize)]
pub struct Display {
    pub id: usize,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub system_picker: bool,
    pub title: Option<String>,
    #[serde(skip)]
    pub target: Target,
}

impl Display {
    pub fn label(&self, kind: Kind) -> String {
        if self.system_picker {
            return match kind {
                Kind::Window => "Janela escolhida no sistema",
                _ => "Tela escolhida no sistema",
            }
            .into();
        }
        if let Some(title) = &self.title {
            return if matches!(self.target, Target::Camera { .. }) {
                format!("Webcam · {title}")
            } else {
                format!("Janela · {title}")
            };
        }
        let primary = if self.primary { " · principal" } else { "" };
        format!(
            "Tela {} · {} × {}{primary}",
            self.id + 1,
            self.width,
            self.height
        )
    }
}

pub fn list(test_pattern: bool) -> Vec<Display> {
    if test_pattern {
        return vec![Display {
            id: 0,
            width: 1920,
            height: 1080,
            primary: true,
            system_picker: false,
            title: None,
            target: Target::Test,
        }];
    }
    let mut displays = platform_displays();
    for (key, camera) in crate::camera::devices() {
        displays.push(Display {
            id: displays.len(),
            width: 0,
            height: 0,
            primary: false,
            system_picker: false,
            title: Some(camera.display_name().to_string()),
            target: Target::Camera { key },
        });
    }
    displays
}

#[cfg(windows)]
pub fn enable_dpi_awareness() {
    use windows_sys::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };

    // Query and capture monitors in physical pixels, including at mixed DPI.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

#[cfg(windows)]
pub fn window_size(handle: u64) -> Option<(u32, u32)> {
    use std::mem::size_of;
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
        UI::WindowsAndMessaging::{GetWindowRect, IsIconic, IsWindowVisible},
    };
    let handle = handle as HWND;
    let mut rect = RECT::default();
    let mut cloaked = 0_u32;
    // HWND is only passed to system APIs that validate the handle.
    unsafe {
        if IsWindowVisible(handle) == 0
            || IsIconic(handle) != 0
            || GetWindowRect(handle, &mut rect) == 0
        {
            return None;
        }
        if DwmGetWindowAttribute(
            handle,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        ) >= 0
            && cloaked != 0
        {
            return None;
        }
    }
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    (width >= 96 && height >= 64).then_some((width as u32, height as u32))
}

#[cfg(windows)]
fn platform_displays() -> Vec<Display> {
    use std::{mem::size_of, ptr::null_mut};

    use windows_sys::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, MONITORINFOF_PRIMARY},
    };

    unsafe extern "system" fn add_monitor(
        handle: HMONITOR,
        _dc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> i32 {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(handle, &mut info) } != 0 {
            // EnumDisplayMonitors invokes this callback synchronously.
            let displays = unsafe { &mut *(data as *mut Vec<Display>) };
            displays.push(Display {
                id: 0,
                width: (info.rcMonitor.right - info.rcMonitor.left) as u32,
                height: (info.rcMonitor.bottom - info.rcMonitor.top) as u32,
                primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
                system_picker: false,
                title: None,
                target: Target::Windows {
                    handle: handle as u64,
                    window: false,
                },
            });
        }
        1
    }

    unsafe extern "system" fn add_window(
        handle: windows_sys::Win32::Foundation::HWND,
        data: LPARAM,
    ) -> i32 {
        let mut text = [0_u16; 384];
        let Some((width, height)) = window_size(handle as u64) else {
            return 1;
        };
        unsafe {
            let size = GetWindowTextW(handle, text.as_mut_ptr(), text.len() as i32);
            if size > 0 {
                let displays = &mut *(data as *mut Vec<Display>);
                displays.push(Display {
                    id: 0,
                    width,
                    height,
                    primary: false,
                    system_picker: false,
                    title: Some(String::from_utf16_lossy(&text[..size as usize])),
                    target: Target::Windows {
                        handle: handle as u64,
                        window: true,
                    },
                });
            }
        }
        1
    }

    let mut displays: Vec<Display> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            std::ptr::null(),
            Some(add_monitor),
            &mut displays as *mut Vec<Display> as LPARAM,
        )
    };
    unsafe {
        EnumWindows(
            Some(add_window),
            &mut displays as *mut Vec<Display> as LPARAM,
        )
    };
    number(displays)
}

#[cfg(not(windows))]
fn platform_displays() -> Vec<Display> {
    #[cfg(target_os = "linux")]
    {
        return linux_displays();
    }
    #[cfg(not(target_os = "linux"))]
    Vec::new()
}

#[cfg(any(windows, target_os = "linux"))]
fn number(mut displays: Vec<Display>) -> Vec<Display> {
    displays.sort_by_key(|display| !display.primary);
    for (id, display) in displays.iter_mut().enumerate() {
        display.id = id;
    }
    displays
}

#[cfg(target_os = "linux")]
pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
        || std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
}

#[cfg(target_os = "linux")]
fn linux_displays() -> Vec<Display> {
    use x11rb::{
        connection::Connection,
        protocol::{
            randr::ConnectionExt,
            xproto::{self, ConnectionExt as _},
        },
    };

    if is_wayland() {
        return vec![Display {
            id: 0,
            width: 0,
            height: 0,
            primary: true,
            system_picker: true,
            title: None,
            target: Target::Wayland,
        }];
    }

    let Ok((connection, screen)) = x11rb::connect(None) else {
        return Vec::new();
    };
    let screen = &connection.setup().roots[screen];
    let root_width = u32::from(screen.width_in_pixels);
    let root_height = u32::from(screen.height_in_pixels);
    let mut displays: Vec<_> = connection
        .randr_get_monitors(screen.root, true)
        .ok()
        .and_then(|request| request.reply().ok())
        .into_iter()
        .flat_map(|reply| reply.monitors)
        .filter_map(|monitor| {
            let (x, y) = (
                u32::try_from(monitor.x).ok()?,
                u32::try_from(monitor.y).ok()?,
            );
            let width = u32::from(monitor.width).min(root_width.saturating_sub(x));
            let height = u32::from(monitor.height).min(root_height.saturating_sub(y));
            (width > 1 && height > 1).then_some(Display {
                id: 0,
                width,
                height,
                primary: monitor.primary,
                system_picker: false,
                title: None,
                target: Target::X11 { x, y },
            })
        })
        .collect();
    if displays.is_empty() && root_width > 1 && root_height > 1 {
        displays.push(Display {
            id: 0,
            width: root_width,
            height: root_height,
            primary: true,
            system_picker: false,
            title: None,
            target: Target::X11 { x: 0, y: 0 },
        });
    }
    let atom = |name: &[u8]| {
        connection
            .intern_atom(true, name)
            .ok()
            .and_then(|request| request.reply().ok())
            .map(|reply| reply.atom)
    };
    let windows = atom(b"_NET_CLIENT_LIST")
        .and_then(|list| {
            connection
                .get_property(false, screen.root, list, xproto::AtomEnum::WINDOW, 0, 4_096)
                .ok()
        })
        .and_then(|request| request.reply().ok())
        .and_then(|reply| reply.value32().map(Iterator::collect::<Vec<u32>>))
        .filter(|windows| !windows.is_empty())
        .or_else(|| {
            connection
                .query_tree(screen.root)
                .ok()
                .and_then(|request| request.reply().ok())
                .map(|reply| reply.children)
        })
        .unwrap_or_default();
    let title_atom = atom(b"_NET_WM_NAME").filter(|&atom| atom != 0);
    for xid in windows {
        let get = |property| {
            connection
                .get_property(false, xid, property, xproto::AtomEnum::ANY, 0, 256)
                .ok()
                .and_then(|request| request.reply().ok())
                .map(|reply| String::from_utf8_lossy(&reply.value).trim().to_owned())
                .filter(|title| !title.is_empty())
        };
        let Some(title) = title_atom
            .and_then(get)
            .or_else(|| get(xproto::AtomEnum::WM_NAME.into()))
        else {
            continue;
        };
        let viewable = connection
            .get_window_attributes(xid)
            .ok()
            .and_then(|request| request.reply().ok())
            .is_some_and(|attributes| attributes.map_state == xproto::MapState::VIEWABLE);
        if !viewable {
            continue;
        }
        let Some(geometry) = connection
            .get_geometry(xid)
            .ok()
            .and_then(|request| request.reply().ok())
        else {
            continue;
        };
        if geometry.width > 1 && geometry.height > 1 {
            displays.push(Display {
                id: 0,
                width: geometry.width.into(),
                height: geometry.height.into(),
                primary: false,
                system_picker: false,
                title: Some(title),
                target: Target::X11Window { xid },
            });
        }
    }
    number(displays)
}
