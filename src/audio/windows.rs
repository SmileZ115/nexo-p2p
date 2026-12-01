use std::{
    ffi::OsString,
    os::windows::ffi::OsStringExt,
    path::Path,
    ptr::null_mut,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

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
use crate::{capture::require, diagnostics::Diagnostics};

const MIX_CAPS: &str = "audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2";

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
        Source::System { exclude_discord } => {
            if *exclude_discord && require_process_loopback().is_ok() {
                if let Some(pid) = find_discord_pid() {
                    return Ok(format!(
                        "wasapi2src name=capture_audio low-latency=true loopback-mode=exclude-process-tree loopback-target-pid={pid}"
                    ));
                }
            }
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
            require("appsrc")?;
            require("appsink")?;
            let mut branches = String::new();
            for index in 0..apps.len() {
                branches.push_str(&format!(
                    "appsrc name=capture_audio_{index} is-live=true format=time do-timestamp=true max-buffers=4 leaky-type=downstream caps={MIX_CAPS} ! queue max-size-buffers=4 leaky=downstream ! capture_audio. "
                ));
            }
            Ok(format!(
                "audiotestsrc name=capture_audio_clock is-live=true wave=silence samplesperbuffer=960 ! {MIX_CAPS} ! queue max-size-buffers=4 leaky=downstream ! capture_audio. {branches} audiomixer name=capture_audio ignore-inactive-pads=true latency=10000000"
            ))
        }
    }
}

pub(super) fn pipeline_candidates(source: &Source) -> Result<Vec<(String, &'static str)>> {
    match source {
        Source::System { exclude_discord } => {
            let mut candidates = Vec::new();
            if *exclude_discord && require_process_loopback().is_ok() {
                if let Some(pid) = find_discord_pid() {
                    candidates.push((
                        format!(
                            "wasapi2src name=capture_audio low-latency=true loopback-mode=exclude-process-tree loopback-target-pid={pid}"
                        ),
                        "saída padrão (sem Discord)",
                    ));
                }
            }
            if gst::ElementFactory::find("wasapi2src").is_some() {
                candidates.push((
                    "wasapi2src name=capture_audio loopback=true low-latency=true".into(),
                    "saída padrão",
                ));
            }
            if gst::ElementFactory::find("wasapisrc").is_some() {
                candidates.push((
                    "wasapisrc name=capture_audio loopback=true low-latency=true".into(),
                    "saída padrão (WASAPI)",
                ));
            }
            if candidates.is_empty() {
                require("wasapisrc")?;
            }
            Ok(candidates)
        }
        Source::Applications(_) => Ok(vec![(pipeline(source)?, source.label())]),
    }
}

#[derive(Default)]
pub struct AppCapture {
    stop: Arc<AtomicBool>,
}

impl AppCapture {
    pub fn start(
        source: &Source,
        pipeline: &gst::Pipeline,
        log: Diagnostics,
    ) -> Result<Option<Self>> {
        let Source::Applications(apps) = source else {
            return Ok(None);
        };
        let capture = Self::default();
        for (index, app) in apps.iter().cloned().enumerate() {
            let output = pipeline
                .by_name(&format!("capture_audio_{index}"))
                .and_downcast::<gst_app::AppSrc>()
                .context("Entrada de áudio indisponível.")?;
            let stop = capture.stop.clone();
            let log = log.clone();
            thread::Builder::new().name(format!("janjinha-wasapi-{index}")).spawn(move || {
                let Target { pid, created } = app.target;
                let label = crate::diagnostics::label(&app.label);
                while !stop.load(Ordering::Relaxed) {
                    if !process_info(pid).is_some_and(|(current, _)| current == created) {
                        log.warn("áudio", format_args!("{label} · PID {pid} encerrou. Selecione a nova instância em Trocar áudio."));
                        break;
                    }
                    match capture_process(pid, &output, &stop, &log, &label) {
                        Ok(()) => break,
                        Err(error) if !stop.load(Ordering::Relaxed) => {
                            log.warn("áudio", format_args!("{label} · PID {pid} · {error:#} · tentando novamente em 5 s"));
                        }
                        Err(_) => break,
                    }
                    for _ in 0..50 {
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            })?;
        }
        Ok(Some(capture))
    }
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // A WASAPI activation can block inside Windows. Let its worker own
        // teardown so closing a transmission cannot block the session lock.
    }
}

fn capture_process(
    pid: u32,
    output: &gst_app::AppSrc,
    stop: &AtomicBool,
    log: &Diagnostics,
    label: &str,
) -> Result<()> {
    let pipeline = gst::parse::launch(&format!(
        "wasapi2src low-latency=true loopback-mode=include-process-tree loopback-target-pid={pid} ! audioconvert ! audioresample ! {MIX_CAPS} ! appsink name=pcm sync=false max-buffers=4 drop=true"
    ))?.downcast::<gst::Pipeline>().map_err(|_| anyhow::anyhow!("Pipeline WASAPI indisponível."))?;
    let sink = pipeline
        .by_name("pcm")
        .and_downcast::<gst_app::AppSink>()
        .context("Saída WASAPI indisponível.")?;
    let bus = pipeline
        .bus()
        .context("Canal de eventos WASAPI indisponível.")?;
    let result = (|| {
        let state = pipeline.set_state(gst::State::Playing);
        let mut first = true;
        let mut last_sample = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            while let Some(message) = bus.pop() {
                match message.view() {
                    gst::MessageView::Error(error) => {
                        anyhow::bail!("{} · {}", error.error(), error.debug().unwrap_or_default())
                    }
                    gst::MessageView::Eos(..) => anyhow::bail!("Fluxo WASAPI encerrado."),
                    _ => {}
                }
            }
            state.context("Falha ao iniciar WASAPI.")?;
            if let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) {
                last_sample = Instant::now();
                let mut buffer = sample.buffer_owned().context("Amostra WASAPI vazia.")?;
                buffer.make_mut().set_pts(gst::ClockTime::NONE);
                buffer.make_mut().set_dts(gst::ClockTime::NONE);
                if output.push_buffer(buffer).is_err() {
                    break;
                }
                if first {
                    log.info(
                        "áudio",
                        format_args!("{label} · PID {pid} · primeiras amostras WASAPI"),
                    );
                    first = false;
                }
            } else if last_sample.elapsed() >= Duration::from_secs(3) {
                anyhow::bail!("WASAPI ficou 3 s sem entregar amostras. O fluxo será reaberto.");
            }
        }
        Ok(())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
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

fn find_discord_pid() -> Option<u32> {
    let mut pids = Vec::<u32>::new();
    unsafe {
        let _ = EnumWindows(Some(collect_all_pids), &mut pids as *mut _ as LPARAM);
    }
    pids.sort_unstable();
    pids.dedup();
    pids.into_iter()
        .filter_map(|pid| {
            let (created, name) = process_info(pid)?;
            let name = name?.to_ascii_lowercase();
            let is_discord = matches!(
                name.as_str(),
                "discord"
                    | "discordptb"
                    | "discordcanary"
                    | "vesktop"
                    | "armcord"
                    | "equibop"
                    | "legcord"
                    | "dorion"
            );
            is_discord.then_some((created, pid))
        })
        .min_by_key(|(created, _)| *created)
        .map(|(_, pid)| pid)
}

unsafe extern "system" fn collect_all_pids(window: HWND, data: LPARAM) -> i32 {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(window, &mut pid);
        if pid != 0 && pid != std::process::id() {
            let pids = &mut *(data as *mut Vec<u32>);
            pids.push(pid);
        }
    }
    1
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
