use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::quality::{Performance, VideoProfile};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMode {
    #[default]
    System,
    Application,
}

#[derive(Clone, Copy, Default, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    #[default]
    Automatic,
    Vp8,
    OpenH264,
}

impl VideoEncoder {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Vp8, Self::OpenH264];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automático",
            Self::Vp8 => "VP8 · CPU",
            Self::OpenH264 => "OpenH264 · CPU",
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpusMode {
    #[default]
    Music,
    Voice,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
pub struct OpusSettings {
    pub mode: OpusMode,
    pub kbps: u32,
    pub stereo: bool,
    pub fec: bool,
    pub dtx: bool,
}

impl Default for OpusSettings {
    fn default() -> Self {
        Self {
            mode: OpusMode::Music,
            kbps: 128,
            stereo: true,
            fec: true,
            dtx: false,
        }
    }
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Mocha,
    Latte,
    Frappe,
    Macchiato,
    Graphite,
}

impl Theme {
    pub const ALL: [Self; 5] = [
        Self::Mocha,
        Self::Latte,
        Self::Frappe,
        Self::Macchiato,
        Self::Graphite,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mocha => "Escuro · Catppuccin Mocha",
            Self::Latte => "Claro · Catppuccin Latte",
            Self::Frappe => "Catppuccin Frappé",
            Self::Macchiato => "Catppuccin Macchiato",
            Self::Graphite => "Grafite",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub hardware: bool,
    pub audio_mode: AudioMode,
    pub opus: OpusSettings,
    pub encoder: VideoEncoder,
    pub theme: Theme,
    pub performance: Option<Performance>,
    pub volume: u32,
    pub auto_watch: bool,
    pub log_directory: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            hardware: true,
            audio_mode: AudioMode::System,
            opus: OpusSettings::default(),
            encoder: VideoEncoder::default(),
            theme: Theme::default(),
            performance: None,
            volume: 100,
            auto_watch: false,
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
        settings.opus.kbps = settings.opus.kbps.clamp(24, 256);
        settings.log_directory = settings.log_directory.filter(|path| path.is_absolute());
        settings
    }

    pub fn recommended(&self) -> VideoProfile {
        self.performance
            .as_ref()
            .map_or_else(VideoProfile::default, Performance::recommended)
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
