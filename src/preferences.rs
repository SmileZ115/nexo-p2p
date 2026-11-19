use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    #[default]
    System,
    Application,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub hardware: bool,
    pub audio_mode: AudioMode,
    pub volume: u32,
    pub log_directory: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            hardware: true,
            audio_mode: AudioMode::System,
            volume: 100,
            log_directory: None,
        }
    }
}

impl Preferences {
    pub fn load() -> Self {
        let mut settings: Self = settings_file()
            .and_then(|path| fs::read(path).ok())
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default();
        settings.volume = settings.volume.min(150);
        settings.log_directory = settings.log_directory.filter(|path| path.is_absolute());
        settings
    }

    pub fn save(&self) -> io::Result<()> {
        let path = settings_file()
            .ok_or_else(|| io::Error::other("Pasta de configuração indisponível."))?;
        fs::create_dir_all(path.parent().unwrap())?;
        let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
        let data = serde_json::to_vec_pretty(self)?;
        fs::write(&temporary, data)?;
        if let Err(error) = fs::rename(&temporary, path) {
            let _ = fs::remove_file(temporary);
            return Err(error);
        }
        Ok(())
    }
}

fn settings_file() -> Option<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    root.map(|root| root.join("janjinha").join("config.json"))
}
