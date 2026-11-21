use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::Path, ptr::null_mut};

use anyhow::{Context, Result, ensure};
use gst::prelude::*;
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HWND, LPARAM},
    System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    },
    UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    },
};

use super::{App, Source};
use crate::capture::require;

#[derive(Clone)]
pub(super) struct Target {
    pid: u32,
    created: u64,
}

pub(super) fn applications() -> Result<Vec<App>> {
    require_process_loopback()?;
    let mut windows = Vec::<(u32, String)>::new();
    // EnumWindows invokes the callback synchronously and does not retain its argument.
    let success = unsafe { EnumWindows(Some(add_window), &mut windows as *mut _ as LPARAM) };
    ensure!(
        success != 0,
        "Não foi possível consultar os aplicativos abertos."
    );
    windows.sort_by_key(|(pid, _)| *pid);
    windows.dedup_by_key(|(pid, _)| *pid);
    Ok(windows
        .into_iter()
        .filter_map(|(pid, title)| {
            let (created, name) = process_info(pid)?;
            let label = name.map_or_else(|| title.clone(), |name| format!("{name} · {title}"));
            Some(App {
                label,
                icon: None,
                key: format!("{pid}-{created}"),
                target: Target { pid, created },
            })
        })
        .collect())
}

pub(super) fn pipeline(source: &Source) -> Result<String> {
    match source {
        Source::System => {
            let element = if gst::ElementFactory::find("wasapi2src").is_some() {
                "wasapi2src"
            } else {
                "wasapisrc"
            };
            require(element)?;
            Ok(format!(
                "{element} name=capture_audio loopback=true low-latency=true"
            ))
        }
        Source::Applications(apps) => {
            require_process_loopback()?;
            ensure!(!apps.is_empty(), "Selecione pelo menos um aplicativo.");
            require("audiotestsrc")?;
            require("audioconvert")?;
            require("audioresample")?;
            require("audiomixer")?;
            let mut branches = String::new();
            for (index, app) in apps.iter().enumerate() {
                let Target { pid, created } = app.target;
                ensure!(
                    process_info(pid).is_some_and(|(current, _)| current == created),
                    "O aplicativo {} saiu ou reiniciou. Atualize a lista de fontes.",
                    app.label
                );
                branches.push_str(&format!(
                    "wasapi2src name=capture_audio_{index} low-latency=true loopback-mode=include-process-tree loopback-target-pid={pid} ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 ! queue max-size-buffers=4 leaky=downstream ! capture_audio. "
                ));
            }
            Ok(format!(
                "audiotestsrc name=capture_audio_clock is-live=true wave=silence samplesperbuffer=960 ! audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 ! queue max-size-buffers=4 leaky=downstream ! capture_audio. {branches} audiomixer name=capture_audio ignore-inactive-pads=true latency=10000000"
            ))
        }
    }
}

fn require_process_loopback() -> Result<()> {
    let element = gst::ElementFactory::make("wasapi2src").build().context(
        "A captura por aplicativo requer o componente WASAPI2 do pacote para Windows 11.",
    )?;
    ensure!(
        element.has_property("loopback-target-pid") && element.has_property("loopback-mode"),
        "A versão do WASAPI2 instalada não oferece captura por aplicativo."
    );
    Ok(())
}

unsafe extern "system" fn add_window(window: HWND, data: LPARAM) -> i32 {
    let mut title = [0_u16; 384];
    let mut pid = 0;
    unsafe {
        if IsWindowVisible(window) == 0 {
            return 1;
        }
        let size = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
        GetWindowThreadProcessId(window, &mut pid);
        if size > 0 && pid != 0 && pid != std::process::id() {
            let windows = &mut *(data as *mut Vec<(u32, String)>);
            windows.push((pid, String::from_utf16_lossy(&title[..size as usize])));
        }
    }
    1
}

fn process_info(pid: u32) -> Option<(u64, Option<String>)> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process == null_mut() {
        return None;
    }
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let mut path = [0_u16; 1024];
    let mut size = path.len() as u32;
    let (has_times, has_path) = unsafe {
        let times = GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
        let path_result = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut size);
        CloseHandle(process);
        (times != 0, path_result != 0)
    };
    if !has_times || exited.dwLowDateTime != 0 || exited.dwHighDateTime != 0 {
        return None;
    }
    let name = has_path
        .then(|| OsString::from_wide(&path[..size as usize]))
        .and_then(|path| {
            Path::new(&path)
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        });
    let created = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
    Some((created, name))
}
