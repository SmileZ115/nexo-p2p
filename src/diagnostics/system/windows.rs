use std::{mem::size_of, ptr::null};

use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
use windows_sys::Win32::{
    Graphics::Gdi::{
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER, DISPLAY_DEVICEW,
        EnumDisplayDevicesW,
    },
    System::{
        Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW},
    },
    UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION},
};

use crate::diagnostics::{Diagnostics, label};

pub(super) fn record(log: &Diagnostics) {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let build = if unsafe { RtlGetVersion(&mut version) } == 0 {
        format!(
            "{}.{}.{}",
            version.dwMajorVersion, version.dwMinorVersion, version.dwBuildNumber
        )
    } else {
        "indisponível".into()
    };
    let release = registry_string(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "DisplayVersion",
    );
    log.environment(
        "sistema",
        format_args!(
            "Windows · compilação={build} · versão={}",
            release.as_deref().unwrap_or("indisponível"),
        ),
    );
    log.environment(
        "sessão",
        format_args!(
            "Compositor=DWM · sessão={}",
            if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
                "remota"
            } else {
                "local"
            },
        ),
    );
    let cpu = registry_string(
        r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
        "ProcessorNameString",
    );
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let ram = if unsafe { GlobalMemoryStatusEx(&mut memory) } != 0 {
        format!("{} MiB", memory.ullTotalPhys / (1024 * 1024))
    } else {
        "indisponível".into()
    };
    log.environment(
        "hardware",
        format_args!(
            "CPU={} · RAM={ram}",
            cpu.as_deref().unwrap_or("indisponível")
        ),
    );
    record_gpus(log);
}

fn record_gpus(log: &Diagnostics) {
    let mut gpus: Vec<(String, String, usize, usize)> = Vec::new();
    for index in 0..32 {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if unsafe { EnumDisplayDevicesW(null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0 {
            continue;
        }
        let name = label(&from_wide(&device.DeviceString));
        let key = from_wide(&device.DeviceKey);
        let driver = key
            .strip_prefix(r"\Registry\Machine\")
            .and_then(|path| registry_string(path, "DriverVersion"))
            .unwrap_or_else(|| "indisponível".into());
        let attached = usize::from(device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0);
        if let Some(entry) = gpus
            .iter_mut()
            .find(|(n, d, _, _)| n == &name && d == &driver)
        {
            entry.2 += attached;
            entry.3 += 1;
        } else {
            gpus.push((name, driver, attached, 1));
        }
    }
    if gpus.is_empty() {
        log.environment("hardware", "Adaptadores de vídeo indisponíveis.");
        return;
    }
    gpus.sort_by_key(|(_, _, attached, _)| std::cmp::Reverse(*attached));
    for (name, driver, attached, total) in gpus {
        let displays = if attached > 0 {
            format!("sim ({attached}/{total})")
        } else {
            format!("não (0/{total})")
        };
        log.environment(
            "hardware",
            format_args!("GPU {name} · driver={driver} · telas conectadas={displays}"),
        );
    }
}

fn registry_string(key: &str, name: &str) -> Option<String> {
    let key: Vec<_> = key.encode_utf16().chain([0]).collect();
    let name: Vec<_> = name.encode_utf16().chain([0]).collect();
    let mut value = [0_u16; 256];
    let mut bytes = size_of::<[u16; 256]>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            value.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    (result == 0).then(|| label(&from_wide(&value)))
}

fn from_wide(text: &[u16]) -> String {
    let end = text
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}
