use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::{
    diagnostics::Diagnostics,
    preferences::{read_config, write_config},
    profile::BadgeLevels,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Totals {
    broadcast: Duration,
    watch: Duration,
}

pub(super) struct Activity {
    totals: Totals,
    sampled: Instant,
    saved: Instant,
    active: (bool, bool),
    dirty: bool,
}

impl Activity {
    const FILE: &str = "atividade.json";

    pub fn load() -> Self {
        let now = Instant::now();
        Self {
            totals: read_config(Self::FILE),
            sampled: now,
            saved: now,
            active: (false, false),
            dirty: false,
        }
    }

    pub fn tick(&mut self, broadcast: bool, watch: bool, log: &Diagnostics) -> BadgeLevels {
        let now = Instant::now();
        let elapsed = now.duration_since(self.sampled).min(Duration::from_secs(2));
        self.sampled = now;
        if self.active.0 {
            self.totals.broadcast = self.totals.broadcast.saturating_add(elapsed);
        }
        if self.active.1 {
            self.totals.watch = self.totals.watch.saturating_add(elapsed);
        }
        self.dirty |= self.active.0 || self.active.1;
        self.active = (broadcast, watch);
        if now.duration_since(self.saved) >= Duration::from_secs(30) {
            self.save(log);
        }
        BadgeLevels::from_seconds(self.totals.broadcast.as_secs(), self.totals.watch.as_secs())
    }

    pub fn save(&mut self, log: &Diagnostics) {
        self.saved = Instant::now();
        if self.dirty {
            match write_config(Self::FILE, &self.totals) {
                Ok(()) => self.dirty = false,
                Err(error) => log.warn(
                    "perfil",
                    format_args!("Falha ao salvar tempo de atividade · {error}"),
                ),
            }
        }
    }
}
