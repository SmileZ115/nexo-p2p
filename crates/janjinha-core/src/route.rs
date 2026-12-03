//! When to log the network route of a connection.
//!
//! A connection starts on a relay and moves to a direct path once hole
//! punching succeeds (or stays on the relay when it fails), so the route at
//! connect time says little. The log needs every switch, when it happens,
//! and a reminder now and then of where each connection stands.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// How often a connection whose route does not change is reported again.
const STILL_EVERY: Duration = Duration::from_secs(30);

/// Path a QUIC connection's packets take. Friends tell each other their
/// routes, so a value this version does not know reads as `Unknown`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    Direct,
    Relay,
    #[serde(other)]
    Unknown,
}

/// What to log about a connection's route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteReport {
    /// The connection moved to another path.
    Switched { from: Route, to: Route },
    /// The connection is still on this path.
    Still(Route),
}

/// Decides, for one connection, when its route is worth a log line.
#[derive(Clone, Debug)]
pub struct RouteLog {
    route: Route,
    last_report: Instant,
}

impl RouteLog {
    /// A connection that was on `route` when it connected (and was logged).
    pub fn new(now: Instant, route: Route) -> Self {
        Self {
            route,
            last_report: now,
        }
    }

    /// The connection is on `route` at `now`.
    pub fn observe(&mut self, now: Instant, route: Route) -> Option<RouteReport> {
        let report = if route != self.route {
            let from = std::mem::replace(&mut self.route, route);
            RouteReport::Switched { from, to: route }
        } else if now.duration_since(self.last_report) >= STILL_EVERY {
            RouteReport::Still(route)
        } else {
            return None;
        };
        self.last_report = now;
        Some(report)
    }
}
