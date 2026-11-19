#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use super::Diagnostics;

pub(super) fn record(log: &Diagnostics) {
    log.environment(
        "sistema",
        format_args!(
            "SO={} · arquitetura do executável={} · threads disponíveis={}",
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::thread::available_parallelism()
                .map_or_else(|_| "indisponível".into(), |count| count.to_string()),
        ),
    );
    #[cfg(target_os = "linux")]
    linux::record(log);
    #[cfg(windows)]
    windows::record(log);
}
