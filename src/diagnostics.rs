use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

mod system;

const FILE_LIMIT: u64 = 2 * 1024 * 1024;
const RECENT_LIMIT: usize = 512;
const MAX_LOG_FILES: usize = 15;
const MAX_REPORT_FILES: usize = 10;
const MAX_LOG_AGE_SECS: u64 = 14 * 24 * 60 * 60;

#[derive(Clone, Default)]
pub struct Diagnostics(Arc<Mutex<Log>>, Option<Arc<str>>);

#[derive(Default)]
struct Log {
    recent: VecDeque<String>,
    disk: Option<DiskLog>,
    environment: Vec<String>,
}

struct DiskLog {
    path: PathBuf,
    file: File,
    jsonl: File,
    bytes: u64,
}

#[derive(Serialize)]
pub struct LogView {
    pub path: Option<String>,
    pub recent: Vec<String>,
}

impl Diagnostics {
    pub fn open(directory: Option<&Path>) -> Self {
        let log = Self::default();
        let result = log.change_directory(directory);
        log.environment(
            "app",
            format_args!("Janjinha {}", env!("CARGO_PKG_VERSION")),
        );
        if let Err(error) = result {
            log.warn(
                "app",
                format_args!("Gravação em arquivo indisponível · {error}"),
            );
        }
        system::record(&log);
        log
    }

    pub fn directory(&self) -> Option<PathBuf> {
        self.0
            .lock()
            .unwrap()
            .disk
            .as_ref()
            .and_then(|disk| disk.path.parent())
            .map(Path::to_path_buf)
    }

    pub fn for_stream(&self, id: uuid::Uuid) -> Self {
        Self(
            self.0.clone(),
            Some(format!("transmissão={}", &id.simple().to_string()[..8]).into()),
        )
    }

    pub fn change_directory(&self, directory: Option<&Path>) -> std::io::Result<()> {
        let path = directory
            .map(Path::to_path_buf)
            .or_else(state_dir)
            .ok_or_else(|| std::io::Error::other("Pasta padrão de logs indisponível."))?;
        if !path.is_absolute() {
            return Err(std::io::Error::other("Informe um caminho absoluto."));
        }
        if self.directory().as_ref() == Some(&path) {
            return Ok(());
        }
        let now = DateTime::<Utc>::from(SystemTime::now());
        let name = format!(
            "janjinha-{}-{}.log",
            now.format("%Y%m%d-%H%M%S-%3f"),
            std::process::id()
        );
        let mut disk = DiskLog::open(&path, &name)?;
        prune_old_logs(&path, &name);
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &log.environment {
            disk.write(entry)?;
        }
        log.disk = Some(disk);
        drop(log);
        self.info("app", "Registro da sessão em arquivo iniciado.");
        Ok(())
    }

    pub fn environment(&self, event: &'static str, detail: impl std::fmt::Display) {
        self.write("INFO", event, detail, true, false);
    }

    pub fn info(&self, event: &'static str, detail: impl std::fmt::Display) {
        self.write("INFO", event, detail, false, false);
    }

    pub fn warn(&self, event: &'static str, detail: impl std::fmt::Display) {
        self.write("AVISO", event, detail, false, true);
    }

    pub fn panic(&self, detail: impl std::fmt::Display) {
        self.write("ERRO", "crash", detail, false, true);
    }

    fn write(
        &self,
        level: &str,
        event: &str,
        detail: impl std::fmt::Display,
        environment: bool,
        flush: bool,
    ) {
        let time =
            DateTime::<Utc>::from(SystemTime::now()).to_rfc3339_opts(SecondsFormat::Millis, true);
        let detail_text = detail.to_string();
        let entry = match &self.1 {
            Some(scope) => format!("{time} {level} [{event}] {scope} · {detail_text}"),
            None => format!("{time} {level} [{event}] {detail_text}"),
        };
        let json_line = serde_json::json!({
            "ts": time,
            "level": level,
            "event": event,
            "scope": self.1.as_deref(),
            "detail": detail_text,
        })
        .to_string();
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if environment {
            log.environment.push(entry.clone());
        }
        if log.recent.len() >= RECENT_LIMIT {
            log.recent.pop_front();
        }
        if let Some(disk) = &mut log.disk {
            if disk.write(&entry).is_err()
                || disk.write_json(&json_line).is_err()
                || (flush && (disk.file.flush().is_err() || disk.jsonl.flush().is_err()))
            {
                log.disk = None;
            }
        }
        log.recent.push_back(entry);
    }

    pub fn view(&self) -> LogView {
        let log = self.0.lock().unwrap();
        let recent = log
            .recent
            .iter()
            .skip(log.recent.len().saturating_sub(80))
            .cloned()
            .collect();
        LogView {
            path: log
                .disk
                .as_ref()
                .map(|disk| disk.path.to_string_lossy().into_owned()),
            recent,
        }
    }

    pub fn prepare_report(&self) -> std::io::Result<PathBuf> {
        let directory = self
            .directory()
            .or_else(state_dir)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| std::io::Error::other("Pasta de logs indisponível."))?;
        fs::create_dir_all(&directory)?;
        let time = DateTime::<Utc>::from(SystemTime::now());
        let id = uuid::Uuid::new_v4().simple().to_string();
        let path = directory.join(format!(
            "relatorio-janjinha-{}-{}.txt",
            time.format("%Y%m%d-%H%M%S"),
            &id[..8]
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let content = crate::report::sanitize(&self.export());
        let mut file = options.open(&path)?;
        if let Err(error) = writeln!(
            file,
            "Relatório do Janjinha {}\n",
            env!("CARGO_PKG_VERSION")
        )
        .and_then(|_| file.write_all(content.as_bytes()))
        {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Ok(path)
    }

    pub fn export(&self) -> String {
        let log = self.0.lock().unwrap();
        if let Some(disk) = &log.disk {
            if let Ok(current) = fs::read_to_string(&disk.path) {
                let mut content =
                    fs::read_to_string(disk.path.with_extension("log.1")).unwrap_or_default();
                content.push_str(&current);
                return content;
            }
        }
        log.recent.iter().map(|line| format!("{line}\n")).collect()
    }
}

pub fn label(value: &str) -> String {
    let value = value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(180)
        .collect::<String>();
    if value.is_empty() {
        "indisponível".into()
    } else {
        value
    }
}

impl DiskLog {
    fn open(dir: &Path, name: &str) -> std::io::Result<Self> {
        fs::create_dir_all(dir)?;
        let path = dir.join(name);
        let file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)?;
        let jsonl = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(path.with_extension("jsonl"))?;
        Ok(Self {
            path,
            file,
            jsonl,
            bytes: 0,
        })
    }

    fn write(&mut self, entry: &str) -> std::io::Result<()> {
        if self.bytes + entry.len() as u64 + 1 > FILE_LIMIT {
            // Copy before truncating so the same open-file behavior works on Windows.
            fs::copy(&self.path, self.path.with_extension("log.1"))?;
            self.file = File::create(&self.path)?;
            self.jsonl = File::create(self.path.with_extension("jsonl"))?;
            self.bytes = 0;
        }
        writeln!(self.file, "{entry}")?;
        self.bytes += entry.len() as u64 + 1;
        Ok(())
    }

    fn write_json(&mut self, line: &str) -> std::io::Result<()> {
        writeln!(self.jsonl, "{line}")
    }
}

fn state_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("JANJINHA_LOG_DIR")
        .or_else(|| std::env::var_os("NEXO_LOG_DIR"))
        .filter(|dir| !dir.is_empty())
    {
        return Some(dir.into());
    }
    #[cfg(windows)]
    {
        return std::env::var_os("LOCALAPPDATA")
            .map(|dir| PathBuf::from(dir).join("Janjinha").join("Logs"));
    }
    #[cfg(not(windows))]
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
        .map(|dir| dir.join("janjinha"))
}

fn prune_old_logs(dir: &Path, current_name: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let cutoff = SystemTime::now().checked_sub(std::time::Duration::from_secs(MAX_LOG_AGE_SECS));
    let mut logs: Vec<(SystemTime, PathBuf)> = Vec::new();
    let mut reports: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == current_name || !path.is_file() {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        if name.starts_with("janjinha-")
            && (name.ends_with(".log") || name.ends_with(".log.1") || name.ends_with(".jsonl"))
        {
            logs.push((modified, path));
        } else if name.starts_with("relatorio-janjinha-") && name.ends_with(".txt") {
            reports.push((modified, path));
        }
    }
    for (files, keep) in [
        (&mut logs, MAX_LOG_FILES.saturating_sub(1)),
        (&mut reports, MAX_REPORT_FILES),
    ] {
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (index, (modified, path)) in files.iter().enumerate() {
            let expired = cutoff.is_some_and(|limit| *modified < limit);
            if index >= keep || expired {
                let _ = fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_old_logs_keeps_newest_and_ignores_unrelated_files() {
        let dir = std::env::temp_dir().join(format!("janjinha-prune-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let keep_me = dir.join("notes.txt");
        fs::write(&keep_me, "ok").unwrap();
        for i in 0..20 {
            let name = format!("janjinha-20261130-1200{i:02}-000-1.log");
            fs::write(dir.join(name), "log").unwrap();
        }
        let current = "janjinha-20261130-130000-000-2.log";
        fs::write(dir.join(current), "current").unwrap();
        prune_old_logs(&dir, current);
        let remaining: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        assert!(remaining.contains(&"notes.txt".to_owned()));
        assert!(remaining.contains(&current.to_owned()));
        let log_count = remaining.iter().filter(|n| n.ends_with(".log")).count();
        assert_eq!(log_count, MAX_LOG_FILES);
        let _ = fs::remove_dir_all(&dir);
    }
}
