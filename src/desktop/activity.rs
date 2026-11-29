use std::time::{Duration, Instant};

use chrono::Timelike;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    diagnostics::Diagnostics,
    preferences::{read_config, write_config},
    profile::BadgeLevels,
};

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct Totals {
    pub broadcast: Duration,
    pub watch: Duration,
    pub call: Duration,
    pub multistream: Duration,
    pub overnight: Duration,
    pub visits: u32,
    pub completed: bool,
    pub hosted: bool,
    pub reopened: bool,
    pub lan: bool,
    pub reported: bool,
    pub diagnostic: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Sample {
    pub room: Option<Uuid>,
    pub alone: bool,
    pub hosted: bool,
    pub reopened: bool,
    pub lan: bool,
    pub broadcast: usize,
    pub watch: usize,
}

pub(super) struct Activity {
    totals: Totals,
    sampled: Instant,
    saved: Instant,
    active: Sample,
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
            active: Sample::default(),
            dirty: false,
        }
    }

    pub fn totals(&self) -> &Totals {
        &self.totals
    }

    pub fn diagnostic(&mut self, submitted: bool, log: &Diagnostics) {
        if !self.totals.diagnostic || (submitted && !self.totals.reported) {
            self.totals.diagnostic = true;
            self.totals.reported |= submitted;
            self.dirty = true;
            self.save(log);
        }
    }

    pub fn tick(&mut self, current: Sample, log: &Diagnostics) -> BadgeLevels {
        let now = Instant::now();
        let elapsed = now.duration_since(self.sampled).min(Duration::from_secs(2));
        self.sampled = now;
        let previous = std::mem::replace(&mut self.active, current);
        if previous.broadcast > 0 {
            self.totals.broadcast = self.totals.broadcast.saturating_add(elapsed);
            self.totals.completed |= current.broadcast < previous.broadcast;
            self.dirty = true;
        }
        if previous.watch > 0 {
            self.totals.watch = self.totals.watch.saturating_add(elapsed);
            if !previous.alone {
                self.totals.call = self.totals.call.saturating_add(elapsed);
            }
            self.dirty = true;
        }
        if previous.broadcast.saturating_add(previous.watch) >= 2 {
            self.totals.multistream = self.totals.multistream.saturating_add(elapsed);
            self.dirty = true;
        }
        if previous.room.is_some() && chrono::Local::now().hour() < 6 {
            self.totals.overnight = self.totals.overnight.saturating_add(elapsed);
            self.dirty = true;
        }
        let new_visit = current.room.is_some() && current.room != previous.room;
        if new_visit {
            self.totals.visits = self.totals.visits.saturating_add(1);
        }
        if new_visit
            || (current.hosted && !self.totals.hosted)
            || (current.reopened && !self.totals.reopened)
            || (current.lan && !self.totals.lan)
            || (previous.broadcast > 0 && current.broadcast < previous.broadcast)
        {
            self.totals.hosted |= current.hosted;
            self.totals.reopened |= current.reopened;
            self.totals.lan |= current.lan;
            self.dirty = true;
            self.save(log);
        } else if now.duration_since(self.saved) >= Duration::from_secs(30) {
            self.save(log);
        }
        BadgeLevels {
            multistream: self.totals.multistream.as_secs() >= 300,
            regular: self.totals.visits >= 10,
            night_owl: self.totals.overnight.as_secs() >= 1800,
            lan: self.totals.lan,
            ..BadgeLevels::from_seconds(
                self.totals.broadcast.as_secs(),
                self.totals.watch.as_secs(),
            )
        }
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
