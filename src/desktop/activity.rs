use std::time::{Duration, Instant};

use chrono::{Datelike, Timelike};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{diagnostics::Diagnostics, integrity, profile::BadgeLevels};

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(super) struct PeriodTotals {
    pub key: String,
    pub broadcast: Duration,
    pub watch: Duration,
    pub call: Duration,
    pub multistream: Duration,
    pub visits: u32,
    pub completed: u32,
    pub hosted: bool,
}

impl PeriodTotals {
    fn record_time(&mut self, sample: Sample, elapsed: Duration) {
        if sample.broadcast_with_viewers {
            self.broadcast = self.broadcast.saturating_add(elapsed);
        }
        if sample.watch > 0 {
            self.watch = self.watch.saturating_add(elapsed);
            if !sample.alone {
                self.call = self.call.saturating_add(elapsed);
            }
        }
        if sample.broadcast.saturating_add(sample.watch) >= 2 {
            self.multistream = self.multistream.saturating_add(elapsed);
        }
    }

    fn merge(&mut self, other: &Self) {
        if self.key == other.key {
            self.broadcast = self.broadcast.max(other.broadcast);
            self.watch = self.watch.max(other.watch);
            self.call = self.call.max(other.call);
            self.multistream = self.multistream.max(other.multistream);
            self.visits = self.visits.max(other.visits);
            self.completed = self.completed.max(other.completed);
            self.hosted |= other.hosted;
        } else if other.key > self.key {
            *self = other.clone();
        }
    }
}

pub(super) fn current_day_key() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

pub(super) fn current_week_key() -> String {
    let iso = chrono::Local::now().date_naive().iso_week();
    format!("{}-W{:02}", iso.year(), iso.week())
}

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
    pub streams_completed: u32,
    pub hosted: bool,
    pub reopened: bool,
    pub lan: bool,
    pub reported: bool,
    pub diagnostic: bool,
    pub daily: PeriodTotals,
    pub weekly: PeriodTotals,
}

impl Totals {
    pub(super) fn completed_streams(&self) -> u32 {
        self.streams_completed.max(u32::from(self.completed))
    }

    pub(super) fn sync_periods(&mut self, day_key: &str, week_key: &str) -> bool {
        let mut changed = false;
        if self.daily.key != day_key {
            self.daily = PeriodTotals {
                key: day_key.to_owned(),
                ..Default::default()
            };
            changed = true;
        }
        if self.weekly.key != week_key {
            self.weekly = PeriodTotals {
                key: week_key.to_owned(),
                ..Default::default()
            };
            changed = true;
        }
        changed
    }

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
        self.daily.record_time(sample, elapsed);
        self.weekly.record_time(sample, elapsed);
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
        self.streams_completed = self.streams_completed.max(other.streams_completed);
        self.hosted |= other.hosted;
        self.reopened |= other.reopened;
        self.lan |= other.lan;
        self.reported |= other.reported;
        self.diagnostic |= other.diagnostic;
        self.daily.merge(&other.daily);
        self.weekly.merge(&other.weekly);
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
        let mut totals: Totals = integrity::load(Self::FILE).unwrap_or_default();
        totals.sync_periods(&current_day_key(), &current_week_key());
        Self {
            totals,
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
        let day_key = current_day_key();
        let week_key = current_week_key();
        self.dirty |= self.totals.sync_periods(&day_key, &week_key);
        let previous = std::mem::replace(&mut self.active, current);
        self.dirty |= self
            .totals
            .record_time(previous, elapsed, chrono::Local::now().hour() < 6);
        let finished_stream = previous.broadcast > 0 && current.broadcast < previous.broadcast;
        if finished_stream {
            if self.totals.completed && self.totals.streams_completed == 0 {
                self.totals.streams_completed = 1;
            }
            self.totals.completed = true;
            self.totals.streams_completed = self.totals.streams_completed.saturating_add(1);
            self.totals.daily.completed = self.totals.daily.completed.saturating_add(1);
            self.totals.weekly.completed = self.totals.weekly.completed.saturating_add(1);
            self.dirty = true;
        }
        let new_visit = current.room.is_some() && current.room != previous.room;
        if new_visit {
            self.totals.visits = self.totals.visits.saturating_add(1);
            self.totals.daily.visits = self.totals.daily.visits.saturating_add(1);
            self.totals.weekly.visits = self.totals.weekly.visits.saturating_add(1);
        }
        if new_visit
            || (current.hosted && (!self.totals.hosted || !self.totals.daily.hosted || !self.totals.weekly.hosted))
            || (current.reopened && !self.totals.reopened)
            || (current.lan && !self.totals.lan)
            || finished_stream
        {
            self.totals.hosted |= current.hosted;
            self.totals.daily.hosted |= current.hosted;
            self.totals.weekly.hosted |= current.hosted;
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
