#[cfg(target_os = "linux")]
#[path = "audio/pulse.rs"]
mod platform;
#[cfg(windows)]
#[path = "audio/windows.rs"]
mod platform;

use std::path::PathBuf;

use anyhow::Result;

pub use platform::AppCapture;
#[cfg(target_os = "linux")]
pub use platform::record_environment;

#[derive(Clone)]
pub struct App {
    pub label: String,
    pub icon: Option<PathBuf>,
    pub(crate) key: String,
    target: platform::Target,
}

#[derive(Clone)]
pub enum Source {
    System { exclude_discord: bool },
    Applications(Vec<App>),
}

impl Default for Source {
    fn default() -> Self {
        Self::System {
            exclude_discord: true,
        }
    }
}

impl Source {
    pub fn label(&self) -> &'static str {
        match self {
            Self::System {
                exclude_discord: true,
            } => "saída padrão (sem Discord)",
            Self::System {
                exclude_discord: false,
            } => "saída padrão",
            Self::Applications(_) => "aplicativos selecionados",
        }
    }

    pub fn pipeline(&self) -> Result<String> {
        platform::pipeline(self)
    }

    pub fn pipeline_candidates(&self) -> Result<Vec<(String, &'static str)>> {
        platform::pipeline_candidates(self)
    }
}

pub fn applications() -> Result<Vec<App>> {
    let mut apps = platform::applications()?;
    apps.sort_by_cached_key(|app| app.label.to_lowercase());
    Ok(apps)
}
