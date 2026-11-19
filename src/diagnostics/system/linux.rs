use std::{
    env, fs,
    os::{fd::AsRawFd, unix::net::UnixStream},
    path::{Path, PathBuf},
};

use crate::{
    diagnostics::{Diagnostics, label},
    display,
};

pub(super) fn record(log: &Diagnostics) {
    let release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let distribution = release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .or_else(|| release.lines().find_map(|line| line.strip_prefix("NAME=")))
        .unwrap_or_default()
        .trim_matches('"');
    log.environment(
        "sistema",
        format_args!(
            "Distribuição={} · kernel={} · pacote={}",
            label(distribution),
            label(&fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default()),
            if env::var_os("APPIMAGE").is_some() {
                "AppImage"
            } else {
                "nativo"
            },
        ),
    );

    let desktop = env::var("XDG_CURRENT_DESKTOP")
        .or_else(|_| env::var("XDG_SESSION_DESKTOP"))
        .unwrap_or_default();
    let wayland = display::is_wayland();
    let session = if wayland {
        "Wayland"
    } else if env::var_os("DISPLAY").is_some_and(|value| !value.is_empty()) {
        "X11"
    } else {
        "indisponível"
    };
    let compositor = wayland
        .then(wayland_compositor)
        .flatten()
        .unwrap_or_else(|| infer_compositor(&desktop, wayland).into());
    let plasma = env::var("KDE_SESSION_VERSION")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .map(|version| format!(" · Plasma={version}"))
        .unwrap_or_default();
    log.environment(
        "sessão",
        format_args!(
            "Tipo={session} · desktop={} · compositor={}{plasma} · D-Bus de sessão={}",
            label(&desktop),
            label(&compositor),
            if env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
                "configurado"
            } else {
                "automático"
            },
        ),
    );

    let cpu_info = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let cpu = cpu_info
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(key, value)| matches!(key.trim(), "model name" | "Hardware").then_some(value));
    let mem = fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok());
    log.environment(
        "hardware",
        format_args!(
            "CPU={} · RAM={}",
            label(cpu.unwrap_or_default()),
            mem.map_or_else(
                || "indisponível".into(),
                |kib| format!("{} MiB", kib / 1024)
            ),
        ),
    );
    record_gpus(log);
}

fn wayland_compositor() -> Option<String> {
    let display = env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let display = Path::new(&display);
    let socket = if display.is_absolute() {
        display.to_path_buf()
    } else {
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?).join(display)
    };
    let connection = UnixStream::connect(socket).ok()?;
    let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of_val(&peer) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            connection.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut peer as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    if result != 0 || peer.pid <= 0 {
        return None;
    }
    // Some compositors inherit sockets from a session manager.
    let name = fs::read_to_string(format!("/proc/{}/comm", peer.pid)).ok()?;
    let known = [
        "kwin_wayland",
        "gnome-shell",
        "sway",
        "Hyprland",
        "niri",
        "weston",
        "wayfire",
        "river",
        "labwc",
        "cosmic-comp",
        "cage",
        "gamescope",
        "miriway",
    ];
    known.contains(&name.trim()).then_some(name)
}

fn infer_compositor(desktop: &str, wayland: bool) -> &'static str {
    for name in desktop.split(':') {
        match name.to_ascii_lowercase().as_str() {
            "kde" | "plasma" if wayland => return "kwin_wayland (pela sessão)",
            "kde" | "plasma" => return "kwin_x11 (pela sessão)",
            "gnome" => return "gnome-shell (pela sessão)",
            "sway" if wayland => return "sway (pela sessão)",
            "hyprland" if wayland => return "Hyprland (pela sessão)",
            "niri" if wayland => return "niri (pela sessão)",
            _ => {}
        }
    }
    "indisponível"
}

fn record_gpus(log: &Diagnostics) {
    let mut cards: Vec<_> = fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let number = entry
                .file_name()
                .to_str()?
                .strip_prefix("card")?
                .parse::<u32>()
                .ok()?;
            let device = entry.path().join("device");
            device.is_dir().then_some((number, device))
        })
        .collect();
    cards.sort_unstable_by_key(|(number, _)| *number);
    if cards.is_empty() {
        log.environment("hardware", "GPU DRM indisponível.");
    }
    for (number, device) in cards.into_iter().take(16) {
        let vendor = fs::read_to_string(device.join("vendor")).unwrap_or_default();
        let id = fs::read_to_string(device.join("device")).unwrap_or_default();
        let driver = fs::read_link(device.join("driver"))
            .ok()
            .and_then(|path| path.file_name().map(|name| label(&name.to_string_lossy())))
            .unwrap_or_else(|| "indisponível".into());
        let driver_version = fs::read_to_string(device.join("driver/module/version"))
            .ok()
            .map(|version| format!(" · versão do driver={}", label(&version)))
            .unwrap_or_default();
        let vram = fs::read_to_string(device.join("mem_info_vram_total"))
            .ok()
            .and_then(|bytes| bytes.trim().parse::<u64>().ok())
            .map(|bytes| format!(" · VRAM={} MiB", bytes / (1024 * 1024)))
            .unwrap_or_default();
        log.environment(
            "hardware",
            format_args!(
                "GPU card{number} · fabricante={} · IDs PCI={}:{} · driver={driver}{driver_version}{vram}",
                match vendor.trim() {
                    "0x1002" => "AMD",
                    "0x10de" => "NVIDIA",
                    "0x8086" => "Intel",
                    _ => "indisponível",
                },
                label(vendor.trim().trim_start_matches("0x")),
                label(id.trim().trim_start_matches("0x")),
            ),
        );
    }
}
