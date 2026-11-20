#[cfg(target_os = "linux")]
#[path = "audio/pulse.rs"]
mod platform;
#[cfg(windows)]
#[path = "audio/windows.rs"]
mod platform;

use std::path::PathBuf;

use anyhow::Result;

#[cfg(target_os = "linux")]
pub use platform::{AppCapture, record_environment};

#[derive(Clone)]
pub struct App {
    pub label: String,
    pub icon: Option<PathBuf>,
    target: platform::Target,
}

#[derive(Clone, Default)]
pub enum Source {
    #[default]
    System,
    Application(App),
}

impl Source {
    pub fn label(&self) -> &'static str {
        match self {
            Self::System => "saída padrão",
            Self::Application(_) => "aplicativo isolado",
        }
    }

    pub fn pipeline(&self) -> Result<String> {
        platform::pipeline(self)
    }
}

pub fn applications() -> Result<Vec<App>> {
    let mut apps = platform::applications()?;
    apps.sort_by_cached_key(|app| app.label.to_lowercase());
    Ok(apps)
}
