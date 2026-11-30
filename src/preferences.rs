use std::{
    fs,
    io::{self, Write},
    path::PathBuf,
};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{quality::Performance, signal};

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

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowButtons {
    #[default]
    Janjinha,
    Mac,
    System,
}

impl WindowButtons {
    pub const ALL: [Self; 3] = [Self::Janjinha, Self::Mac, Self::System];

    pub fn label(self) -> &'static str {
        match self {
            Self::Janjinha => "Estilo Janjinha",
            Self::Mac => "Estilo Mac",
            Self::System => "Padrão do sistema",
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub nick: String,
    pub avatar: Option<Vec<u8>>,
    pub banner: Option<Vec<u8>>,
    pub profile: crate::profile::Profile,
    pub first_profile_date: Option<chrono::NaiveDate>,
    pub hide_member_since: bool,
    pub creator_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub badge_identity: Option<iroh::SecretKey>,
    #[serde(skip_serializing_if = "crate::profile::recognition::Grants::is_empty")]
    pub badge_grants: crate::profile::recognition::Grants,
    pub turn: Option<String>,
    pub directory: Option<String>,
    pub hardware: bool,
    pub opus: OpusSettings,
    pub ignore_discord_audio: bool,
    pub encoder: VideoEncoder,
    pub theme: Theme,
    pub window_buttons: WindowButtons,
    pub performance: Option<Performance>,
    pub auto_watch: bool,
    pub room_sounds: bool,
    pub log_directory: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            nick: String::new(),
            avatar: None,
            banner: None,
            profile: Default::default(),
            first_profile_date: None,
            hide_member_since: false,
            creator_code: None,
            badge_identity: None,
            badge_grants: Default::default(),
            turn: None,
            directory: None,
            hardware: true,
            opus: OpusSettings::default(),
            ignore_discord_audio: true,
            encoder: VideoEncoder::default(),
            theme: Theme::default(),
            window_buttons: WindowButtons::default(),
            performance: None,
            auto_watch: true,
            room_sounds: true,
            log_directory: None,
        }
    }
}

impl Preferences {
    pub fn load() -> Self {
        let mut settings: Self = read_config("config.json");
        settings.nick = signal::nickname(&settings.nick).unwrap_or_default();
        settings.profile.normalize();
        if !settings.nick.is_empty()
            && (settings.first_profile_date.is_none() || settings.badge_identity.is_none())
        {
            settings.record_profile_date();
            let _ = settings.save();
        }
        settings.opus.kbps = settings.opus.kbps.clamp(24, 256);
        settings.log_directory = settings.log_directory.filter(|path| path.is_absolute());
        settings
    }

    pub fn record_profile_date(&mut self) {
        self.badge_identity
            .get_or_insert_with(iroh::SecretKey::generate);
        self.first_profile_date
            .get_or_insert_with(|| chrono::Local::now().date_naive());
    }

    pub fn save(&self) -> io::Result<()> {
        write_config("config.json", self)
    }
}

pub fn valid_turn(value: &str) -> bool {
    value.len() <= 2048
        && url::Url::parse(value)
            .is_ok_and(|url| matches!(url.scheme(), "turn" | "turns") && url.host_str().is_some())
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ReleaseState {
    active_version: String,
    pub saw_news: bool,
}

impl ReleaseState {
    const FILE: &str = "versao.json";

    pub fn activate() -> Self {
        let mut state: Self = read_config(Self::FILE);
        let version = env!("CARGO_PKG_VERSION");
        if state.active_version != version {
            state.active_version = version.to_owned();
            state.saw_news = false;
            let _ = write_config(Self::FILE, &state);
        }
        state
    }

    pub fn dismiss(&mut self) -> io::Result<()> {
        self.saw_news = true;
        write_config(Self::FILE, self)
    }
}

pub fn read_config<T: serde::de::DeserializeOwned + Default>(file: &str) -> T {
    config_file(file)
        .and_then(|path| fs::read(path).ok())
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

pub fn write_config(file: &str, data: &impl Serialize) -> io::Result<()> {
    let path =
        config_file(file).ok_or_else(|| io::Error::other("Pasta de configuração indisponível."))?;
    fs::create_dir_all(path.parent().unwrap())?;
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    let data = serde_json::to_vec_pretty(data)?;
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        options.open(&temporary)?.write_all(&data)?;
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

pub(crate) fn config_file(file: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let root = std::env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let root = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    // A new storage generation starts with defaults while retaining the old
    // files for anyone who rolls back. Diagnostics use their own directory.
    root.map(|root| root.join("janjinha").join("estado-v2").join(file))
}
