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
    let mut found = false;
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
        found = true;
        let key = from_wide(&device.DeviceKey);
        let driver = key
            .strip_prefix(r"\Registry\Machine\")
            .and_then(|path| registry_string(path, "DriverVersion"));
        log.environment(
            "hardware",
            format_args!(
                "GPU {} · driver={} · tela conectada={}",
                label(&from_wide(&device.DeviceString)),
                driver.as_deref().unwrap_or("indisponível"),
                if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0 {
                    "sim"
                } else {
                    "não"
                },
            ),
        );
    }
    if !found {
        log.environment("hardware", "Adaptadores de vídeo indisponíveis.");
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
