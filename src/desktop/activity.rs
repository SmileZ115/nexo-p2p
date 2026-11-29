use std::time::{Duration, Instant};

use chrono::Timelike;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{diagnostics::Diagnostics, integrity, profile::BadgeLevels};

#[derive(Clone, Default, Deserialize, Serialize)]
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

impl Totals {
    fn record_time(&mut self, sample: Sample, elapsed: Duration, overnight: bool) -> bool {
        if sample.broadcast_with_viewers {
            self.broadcast = self.broadcast.saturating_add(elapsed);
        }
        if sample.watch > 0 {
            self.watch = self.watch.saturating_add(elapsed);
            if !sample.alone {
                self.call = self.call.saturating_add(elapsed);
            }
        }
        let multiple = sample.broadcast.saturating_add(sample.watch) >= 2;
        if multiple {
            self.multistream = self.multistream.saturating_add(elapsed);
        }
        let late = sample.room.is_some() && overnight;
        if late {
            self.overnight = self.overnight.saturating_add(elapsed);
        }
        sample.broadcast_with_viewers || sample.watch > 0 || multiple || late
    }

    fn merge(&mut self, other: &Self) {
        self.broadcast = self.broadcast.max(other.broadcast);
        self.watch = self.watch.max(other.watch);
        self.call = self.call.max(other.call);
        self.multistream = self.multistream.max(other.multistream);
        self.overnight = self.overnight.max(other.overnight);
        self.visits = self.visits.max(other.visits);
        self.completed |= other.completed;
        self.hosted |= other.hosted;
        self.reopened |= other.reopened;
        self.lan |= other.lan;
        self.reported |= other.reported;
        self.diagnostic |= other.diagnostic;
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Sample {
    pub room: Option<Uuid>,
    pub alone: bool,
    pub hosted: bool,
    pub reopened: bool,
    pub lan: bool,
    pub broadcast: usize,
    pub broadcast_with_viewers: bool,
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
            totals: integrity::load(Self::FILE).unwrap_or_default(),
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
        self.dirty |= self
            .totals
            .record_time(previous, elapsed, chrono::Local::now().hour() < 6);
        if previous.broadcast > 0 && current.broadcast < previous.broadcast {
            self.totals.completed = true;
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
            match integrity::update(Self::FILE, |saved: &mut Totals| {
                saved.merge(&self.totals);
                Ok(true)
            }) {
                Ok(saved) => {
                    self.totals = saved;
                    self.dirty = false;
                }
                Err(error) => log.warn(
                    "perfil",
                    format_args!("Falha ao salvar tempo de atividade · {error}"),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcasting_without_viewers_does_not_earn_time() {
        let mut totals = Totals::default();
        let elapsed = Duration::from_secs(10);
        let mut sample = Sample {
            broadcast: 1,
            ..Sample::default()
        };
        assert!(!totals.record_time(sample, elapsed, false));
        assert_eq!(totals.broadcast, Duration::ZERO);
        assert_eq!(totals.watch, Duration::ZERO);
        sample.broadcast_with_viewers = true;
        sample.watch = 1;
        assert!(totals.record_time(sample, elapsed, false));
        assert_eq!(totals.broadcast, elapsed);
        assert_eq!(totals.watch, elapsed);
    }
}
