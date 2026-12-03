//! Path probes: which room members this app keeps an idle connection to.
//!
//! The room learns the route between two friends from the reports of their
//! media connections, and friend forwarding needs a direct route from the
//! forwarder to the viewer. Two friends who are not watching each other had
//! no media connection, so the room did not know they reach each other
//! directly, and a viewer stuck on the relay with the broadcaster could not
//! be forwarded by a friend one direct hop away. An idle probe connection
//! between every pair of members fixes that: iroh hole-punches it like any
//! other connection, keeps retrying while it is open, and its route goes into
//! the reports with the others.
//!
//! One end of each pair dials: the lower id, since both ends compute the same
//! answer. A member says it takes probes by publishing where it can be
//! reached; older versions say nothing and are never dialed, and an app that
//! cannot be reached yet dials every member that can.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// How long after a failed probe it is tried again, doubling with each
/// failure in a row up to [`MAX_RETRY_AFTER`].
pub const RETRY_AFTER: Duration = Duration::from_secs(30);
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(8 * 60);
/// A probe that stayed open this long worked: when it closes it is reopened
/// at once, and its earlier failures are forgotten.
pub const HELD_LONG: Duration = Duration::from_secs(2 * 60);

/// Which members to keep a probe to, and when to try again after one ends.
#[derive(Clone, Debug)]
pub struct Prober<M> {
    waits: BTreeMap<M, Wait>,
}

#[derive(Clone, Copy, Debug)]
struct Wait {
    failures: u32,
    until: Instant,
}

impl<M> Default for Prober<M> {
    fn default() -> Self {
        Self {
            waits: BTreeMap::new(),
        }
    }
}

impl<M: Ord + Clone> Prober<M> {
    /// The members this app should keep a probe open to. `announcing` holds
    /// the members that take probes, this app (`me`) included when it can be
    /// reached. Members that left are forgotten, so one that comes back is
    /// dialed at once.
    pub fn wanted(&mut self, now: Instant, me: &M, announcing: &BTreeSet<M>) -> BTreeSet<M> {
        self.waits.retain(|member, _| announcing.contains(member));
        let reachable = announcing.contains(me);
        announcing
            .iter()
            .filter(|&member| member != me)
            .filter(|&member| !reachable || me < member)
            .filter(|&member| self.waits.get(member).is_none_or(|wait| now >= wait.until))
            .cloned()
            .collect()
    }

    /// The probe to `member` ended: it never connected (`held` is zero) or
    /// closed after being open for `held`.
    pub fn ended(&mut self, member: &M, now: Instant, held: Duration) {
        if held >= HELD_LONG {
            self.waits.remove(member);
            return;
        }
        let failures = self.waits.get(member).map_or(0, |wait| wait.failures) + 1;
        let wait = RETRY_AFTER
            .saturating_mul(1 << (failures - 1).min(16))
            .min(MAX_RETRY_AFTER);
        self.waits.insert(
            member.clone(),
            Wait {
                failures,
                until: now + wait,
            },
        );
    }
}
