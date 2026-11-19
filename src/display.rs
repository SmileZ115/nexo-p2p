use serde::Serialize;

#[derive(Clone, Copy)]
pub enum Target {
    Test,
    #[cfg(windows)]
    Windows {
        handle: u64,
    },
    #[cfg(target_os = "linux")]
    X11 {
        x: u32,
        y: u32,
    },
    #[cfg(target_os = "linux")]
    Wayland,
}

impl Target {
    pub fn name(self) -> &'static str {
        match self {
            Self::Test => "teste",
            #[cfg(windows)]
            Self::Windows { .. } => "Windows · DXGI",
            #[cfg(target_os = "linux")]
            Self::X11 { .. } => "Linux · X11",
            #[cfg(target_os = "linux")]
            Self::Wayland => "Linux · Wayland/PipeWire",
        }
    }

    #[cfg(target_os = "linux")]
    pub fn uses_picker(self) -> bool {
        matches!(self, Self::Wayland)
    }
}

#[derive(Serialize)]
pub struct Display {
    pub id: usize,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub system_picker: bool,
    #[serde(skip)]
    pub target: Target,
}

pub fn list(test_pattern: bool) -> Vec<Display> {
    if test_pattern {
        return vec![Display {
            id: 0,
            width: 1920,
            height: 1080,
            primary: true,
            system_picker: false,
            target: Target::Test,
        }];
    }
    platform_displays()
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
fn platform_displays() -> Vec<Display> {
    use std::{mem::size_of, ptr::null_mut};

    use windows_sys::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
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
                target: Target::Windows {
                    handle: handle as u64,
                },
            });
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
fn linux_displays() -> Vec<Display> {
    use x11rb::{connection::Connection, protocol::randr::ConnectionExt};

    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
        || std::env::var("XDG_SESSION_TYPE")
            .is_ok_and(|value| value.eq_ignore_ascii_case("wayland"));
    if wayland {
        return vec![Display {
            id: 0,
            width: 0,
            height: 0,
            primary: true,
            system_picker: true,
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
            target: Target::X11 { x: 0, y: 0 },
        });
    }
    number(displays)
}
