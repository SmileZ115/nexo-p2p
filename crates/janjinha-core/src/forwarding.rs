//! Which friend forwards a broadcast to a viewer stranded on the relay.
//!
//! Some pairs of friends cannot hole-punch: their connection stays on the
//! relay, which carries under 1 Mb/s with seconds of delay, while a third
//! friend with direct paths to both gets 5–7 Mb/s. That friend can pass the
//! broadcast along, object by object, over two direct hops.
//!
//! Every member gossips its row of the room's reachability matrix (path kind,
//! RTT and goodput to every other member) and what it receives, so every
//! member holds the whole matrix. From it, [`Planner::update`] decides which
//! viewers are stranded and which friend forwards to each: only a friend
//! with direct paths to both ends that gets the stream straight from the
//! broadcaster, has opted in, and has a copy and the upload for it left.
//!
//! Forwarders change rarely, as in End System Multicast: a forwarder is
//! kept unless it leaves, loses a direct leg, or delivers under 90% of the
//! source rate for 10 s while a friend that carries more is free. One that
//! leaves cleanly, or is replaced while its path still works, keeps
//! forwarding for 5 s while the viewer switches.
//!
//! Who decides: the stranded viewer, and the friend admits. The plan is
//! deterministic (same room, same plan, ties broken by id), so every member
//! can compute it and a friend can expect who will ask; but only the viewer
//! acts on its own pairs, by subscribing through the friend its plan names,
//! and that friend accepts with [`Room::can_forward`] against the copies it
//! actually serves. MoQ forwarding is pulled by the viewer's subscription
//! anyway, the viewer is the first to know its own reception, and the
//! friend's own check settles two viewers asking for its last copy at once,
//! which a purely computed assignment cannot while gossip is in flight. A
//! refusal goes back through [`Planner::refused`]. The planner follows the
//! forwarder each viewer reports using, so a member that joins late keeps
//! the room's forwarders instead of reshuffling them.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::route::Route;

/// How long a viewer may get a broadcast over the relay (or not at all)
/// before it counts as stranded. iroh usually moves a new connection to a
/// direct path within a few seconds of connecting.
const STRANDED_AFTER: Duration = Duration::from_secs(10);
/// A forwarded pair whose own path turns direct goes straight once the
/// direct path has held this long.
const DIRECT_FOR: Duration = Duration::from_secs(10);
/// A forwarder delivering under 90% of the source rate for this long is
/// replaced, if a friend that carries more is free.
const DEGRADED_FOR: Duration = Duration::from_secs(10);
/// How long a forwarder keeps forwarding after the viewer is told to move
/// away from it (it is leaving, or a better friend takes over), so the
/// viewer switches without a gap. A member leaving the room should announce
/// it this long before it goes.
pub const DRAIN_FOR: Duration = Duration::from_secs(5);
/// A friend that refused a viewer is not asked again for that viewer for
/// this long: enough for the room's reports to show the copy it gave away.
const REFUSED_FOR: Duration = Duration::from_secs(10);
/// Copies a member forwards at once unless it allows more.
pub const DEFAULT_COPIES: u32 = 1;

/// What member `from` sees of its connection to member `to`. A QUIC
/// connection takes one path both ways, so either end's report gives the
/// route of the pair; goodput is the one direction `from → to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub route: Route,
    /// Since when the connection has been on `route` (for `Unknown`: since
    /// when `from` has been trying to connect). Gossip carries it as an age,
    /// turned into an instant of the receiving clock on arrival.
    pub since: Instant,
    pub rtt_ms: Option<u32>,
    /// What `from` recently delivered to `to`; `None` when it sent nothing.
    pub goodput_kbps: Option<u32>,
}

/// A broadcast a member is subscribed to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Watching<M> {
    /// The rate it arrives at; 0 when nothing arrives.
    pub rate_kbps: u32,
    /// The friend it arrives through; `None` when straight from the
    /// broadcaster (over a direct path or the relay).
    pub forwarder: Option<M>,
}

/// One member of the room, as it describes itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member<M> {
    /// What its own broadcast's encoder produces now (measured, not the
    /// target, so a still screen does not look like a slow forwarder);
    /// `None` when not broadcasting.
    pub broadcast_kbps: Option<u32>,
    /// The broadcasts it is subscribed to, by broadcaster.
    pub watching: BTreeMap<M, Watching<M>>,
    /// The user lets it forward friends' broadcasts.
    pub forwards: bool,
    /// It is about to leave the room (announced [`DRAIN_FOR`] ahead): it
    /// forwards no new copies and its viewers move away.
    pub leaving: bool,
    /// Most copies it forwards at once.
    pub max_copies: u32,
    /// Upload left after its own broadcast, not counting the copies it
    /// forwards (so it does not change when forwarding starts); it must be
    /// at least 1.2x what it forwards. `None` until measured: such a friend
    /// still forwards, but only when no friend with measured upload can.
    pub spare_upload_kbps: Option<u32>,
}

impl<M> Default for Member<M> {
    fn default() -> Self {
        Self {
            broadcast_kbps: None,
            watching: BTreeMap::new(),
            forwards: false,
            leaving: false,
            max_copies: DEFAULT_COPIES,
            spare_upload_kbps: None,
        }
    }
}

/// Everything the room gossips, as one member holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Room<M> {
    pub members: BTreeMap<M, Member<M>>,
    /// Each member's view of its connection to each other member, keyed by
    /// `(from, to)`.
    pub links: BTreeMap<(M, M), Link>,
}

impl<M> Default for Room<M> {
    fn default() -> Self {
        Self {
            members: BTreeMap::new(),
            links: BTreeMap::new(),
        }
    }
}

/// A broadcaster and one of its viewers.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pair<M> {
    pub broadcaster: M,
    pub viewer: M,
}

impl<M> Pair<M> {
    pub fn new(broadcaster: M, viewer: M) -> Self {
        Self {
            broadcaster,
            viewer,
        }
    }
}

/// How a viewer should get a broadcast.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Via<M> {
    /// Straight from the broadcaster: the path is direct, or it has not been
    /// on the relay long enough to count as stranded.
    Straight,
    /// Stranded, and no friend can forward: it stays on the relay.
    Relay,
    /// Through this friend.
    Friend(M),
}

/// A stranded or forwarded pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detour<M> {
    /// The friend forwarding the broadcast; `None` when no friend can.
    pub forwarder: Option<M>,
    /// The previous forwarder, which keeps forwarding until this instant
    /// while the viewer moves to `forwarder` (or back to the relay).
    pub draining: Option<(M, Instant)>,
}

/// Who forwards what, for every pair that is stranded or forwarded. Pairs
/// not listed get their broadcast straight from the broadcaster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan<M> {
    pub detours: BTreeMap<Pair<M>, Detour<M>>,
}

impl<M> Default for Plan<M> {
    fn default() -> Self {
        Self {
            detours: BTreeMap::new(),
        }
    }
}

impl<M: Ord + Clone> Plan<M> {
    pub fn via(&self, broadcaster: &M, viewer: &M) -> Via<M> {
        match self.detour(broadcaster, viewer) {
            None => Via::Straight,
            Some(Detour {
                forwarder: Some(forwarder),
                ..
            }) => Via::Friend(forwarder.clone()),
            Some(_) => Via::Relay,
        }
    }

    /// The forwarder the viewer is moving away from, and until when it
    /// still forwards.
    pub fn draining(&self, broadcaster: &M, viewer: &M) -> Option<&(M, Instant)> {
        self.detour(broadcaster, viewer)?.draining.as_ref()
    }

    /// The pairs `member` forwards, those it is draining included.
    pub fn forwarded_by(&self, member: &M) -> Vec<Pair<M>> {
        self.detours
            .iter()
            .filter(|(_, detour)| {
                detour.forwarder.as_ref() == Some(member)
                    || detour.draining.as_ref().is_some_and(|(f, _)| f == member)
            })
            .map(|(pair, _)| pair.clone())
            .collect()
    }

    fn detour(&self, broadcaster: &M, viewer: &M) -> Option<&Detour<M>> {
        self.detours
            .get(&Pair::new(broadcaster.clone(), viewer.clone()))
    }
}

/// Why a friend does not forward a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// It is the broadcaster or the viewer.
    NotAThirdFriend,
    /// It has not opted in, is leaving, or is not in the room.
    NotForwarding,
    /// Its path from the broadcaster or to the viewer is not direct.
    RelayedLeg,
    /// It gets the broadcast through a forwarder itself: no chains.
    NotStraight,
    /// It already forwards as many copies as it allows.
    NoCopyLeft,
    /// Its measured spare upload is under 1.2x what it would forward.
    NotEnoughUpload,
}

/// Copies a forwarder already carries in a plan.
#[derive(Clone, Copy, Debug, Default)]
struct Load {
    copies: u32,
    kbps: u64,
}

impl Load {
    fn add(&mut self, kbps: u32) {
        self.copies += 1;
        self.kbps += u64::from(kbps);
    }

    fn remove(&mut self, kbps: u32) {
        self.copies = self.copies.saturating_sub(1);
        self.kbps = self.kbps.saturating_sub(u64::from(kbps));
    }
}

impl<M: Ord + Clone> Room<M> {
    /// The connection between `from` and `to`: `from`'s report, else `to`'s.
    fn leg(&self, from: &M, to: &M) -> Option<&Link> {
        self.links
            .get(&(from.clone(), to.clone()))
            .or_else(|| self.links.get(&(to.clone(), from.clone())))
    }

    fn direct(&self, from: &M, to: &M) -> bool {
        self.leg(from, to)
            .is_some_and(|link| link.route == Route::Direct)
    }

    fn bitrate(&self, broadcaster: &M) -> u32 {
        self.members
            .get(broadcaster)
            .and_then(|member| member.broadcast_kbps)
            .unwrap_or(0)
    }

    /// Whether `member` gets `broadcaster`'s stream from the broadcaster
    /// itself, not through another forwarder.
    fn straight(&self, member: &M, broadcaster: &M) -> bool {
        self.members
            .get(member)
            .and_then(|member| member.watching.get(broadcaster))
            .is_some_and(|watching| watching.forwarder.is_none() && watching.rate_kbps > 0)
    }

    /// Every broadcast some member is subscribed to.
    fn watched_pairs(&self) -> BTreeSet<Pair<M>> {
        self.members
            .iter()
            .flat_map(|(viewer, member)| {
                member
                    .watching
                    .keys()
                    .filter(move |&broadcaster| {
                        broadcaster != viewer && self.bitrate(broadcaster) > 0
                    })
                    .map(move |broadcaster| Pair::new(broadcaster.clone(), viewer.clone()))
            })
            .collect()
    }

    /// Whether `forwarder` takes `pair` on top of the pairs it forwards now
    /// (`serving`, draining ones left out): what a friend checks when a
    /// viewer asks it to forward. The viewer's plan already expects a yes;
    /// a no settles two viewers asking for the last copy at once.
    pub fn can_forward(
        &self,
        forwarder: &M,
        pair: &Pair<M>,
        serving: &[Pair<M>],
    ) -> Result<(), Refusal> {
        let mut load = Load::default();
        for other in serving.iter().filter(|&other| other != pair) {
            load.add(self.bitrate(&other.broadcaster));
        }
        self.check(forwarder, pair, load)
    }

    /// Whether `forwarder` may carry `pair` on top of `load`.
    fn check(&self, forwarder: &M, pair: &Pair<M>, load: Load) -> Result<(), Refusal> {
        if *forwarder == pair.broadcaster || *forwarder == pair.viewer {
            return Err(Refusal::NotAThirdFriend);
        }
        let member = self.members.get(forwarder).ok_or(Refusal::NotForwarding)?;
        if !member.forwards || member.leaving {
            return Err(Refusal::NotForwarding);
        }
        if !self.direct(&pair.broadcaster, forwarder) || !self.direct(forwarder, &pair.viewer) {
            return Err(Refusal::RelayedLeg);
        }
        if !self.straight(forwarder, &pair.broadcaster) {
            return Err(Refusal::NotStraight);
        }
        if load.copies >= member.max_copies {
            return Err(Refusal::NoCopyLeft);
        }
        let needed = load.kbps + u64::from(self.bitrate(&pair.broadcaster));
        match member.spare_upload_kbps {
            Some(spare) if u64::from(spare) * 5 < needed * 6 => Err(Refusal::NotEnoughUpload),
            _ => Ok(()),
        }
    }

    fn eligible(&self, forwarder: &M, pair: &Pair<M>, load: Load) -> bool {
        self.check(forwarder, pair, load).is_ok()
    }

    /// Whether `forwarder` could pass `pair` on at all: it is in the room,
    /// both legs are direct and it gets the stream straight from the
    /// broadcaster (no chains).
    fn delivers(&self, forwarder: &M, pair: &Pair<M>) -> bool {
        self.members.contains_key(forwarder)
            && self.direct(&pair.broadcaster, forwarder)
            && self.direct(forwarder, &pair.viewer)
            && self.straight(forwarder, &pair.broadcaster)
    }

    /// How the viewer of `pair` gets it now.
    fn reception(&self, pair: &Pair<M>) -> Option<&Watching<M>> {
        self.members
            .get(&pair.viewer)?
            .watching
            .get(&pair.broadcaster)
    }

    /// What `forwarder` can pass on to the viewer: the lower of the rate it
    /// gets the broadcast at and its goodput to the viewer (a leg that
    /// carried nothing yet is assumed to carry what arrives). Anything from
    /// 90% of the source rate up counts as the whole stream, so measurement
    /// noise does not outweigh a shorter detour.
    fn capacity(&self, forwarder: &M, pair: &Pair<M>) -> u32 {
        let received = self
            .members
            .get(forwarder)
            .and_then(|member| member.watching.get(&pair.broadcaster))
            .map_or(0, |watching| watching.rate_kbps);
        let goodput = self
            .links
            .get(&(forwarder.clone(), pair.viewer.clone()))
            .and_then(|link| link.goodput_kbps)
            .unwrap_or(u32::MAX);
        received
            .min(goodput)
            .min(whole_stream(self.bitrate(&pair.broadcaster)))
    }

    /// RTT from the broadcaster through `forwarder` to the viewer.
    fn detour_ms(&self, forwarder: &M, pair: &Pair<M>) -> u64 {
        let rtt = |from: &M, to: &M| {
            self.leg(from, to)
                .and_then(|link| link.rtt_ms)
                .map_or(u64::from(u32::MAX), u64::from)
        };
        rtt(&pair.broadcaster, forwarder) + rtt(forwarder, &pair.viewer)
    }

    /// Orders candidates for `pair`, best first: a measured spare upload
    /// before an unmeasured one, then what they can pass on, then the
    /// shorter detour, then the lower id so every member agrees.
    fn rank<'a>(&self, forwarder: &'a M, pair: &Pair<M>) -> (bool, Reverse<u32>, u64, &'a M) {
        let unmeasured = self
            .members
            .get(forwarder)
            .is_none_or(|member| member.spare_upload_kbps.is_none());
        (
            unmeasured,
            Reverse(self.capacity(forwarder, pair)),
            self.detour_ms(forwarder, pair),
            forwarder,
        )
    }

    /// Members that may carry `pair` on top of what `loads` gives them.
    fn candidates<'a>(
        &'a self,
        pair: &'a Pair<M>,
        loads: &'a BTreeMap<M, Load>,
    ) -> impl Iterator<Item = &'a M> + 'a {
        self.members.keys().filter(move |&forwarder| {
            let load = loads.get(forwarder).copied().unwrap_or_default();
            self.eligible(forwarder, pair, load)
        })
    }
}

/// The rate from which a stream counts as received whole: 90% of `kbps`.
fn whole_stream(kbps: u32) -> u32 {
    (u64::from(kbps) * 9 / 10) as u32
}

/// What the planner remembers about a stranded or forwarded pair.
#[derive(Clone, Debug)]
struct Memory<M> {
    forwarder: Option<M>,
    /// Since when the viewer has got under 90% of the source rate through
    /// `forwarder`.
    degraded_since: Option<Instant>,
    draining: Option<(M, Instant)>,
    /// The forwarder the viewer was last moved away from: until the viewer
    /// reports something else, a report naming it is stale.
    left: Option<M>,
    /// Friends that refused this pair, and until when they are not asked.
    refused: BTreeMap<M, Instant>,
}

impl<M> Default for Memory<M> {
    fn default() -> Self {
        Self {
            forwarder: None,
            degraded_since: None,
            draining: None,
            left: None,
            refused: BTreeMap::new(),
        }
    }
}

impl<M: Ord + Clone> Memory<M> {
    fn refused(&self, forwarder: &M, now: Instant) -> bool {
        self.refused
            .get(forwarder)
            .is_some_and(|&until| now < until)
    }

    /// Follows the forwarder the viewer reports using: the viewer decides,
    /// and a member that joined late learns the room's forwarders this way.
    /// A report still naming the forwarder the viewer was moved away from
    /// only says the move has not happened (or not been heard of) yet.
    fn follow(&mut self, reported: Option<M>) {
        if reported == self.left {
            return;
        }
        self.left = None;
        if let Some(reported) = reported
            && self.forwarder.as_ref() != Some(&reported)
        {
            self.take(reported);
            self.degraded_since = None;
        }
    }

    /// The viewer moves away from `forwarder`, which keeps forwarding until
    /// `drain_until` if given.
    fn leave(&mut self, forwarder: M, drain_until: Option<Instant>) {
        self.forwarder = None;
        self.degraded_since = None;
        self.draining = drain_until.map(|until| (forwarder.clone(), until));
        self.left = Some(forwarder);
    }

    fn take(&mut self, forwarder: M) {
        if self.draining.as_ref().is_some_and(|(f, _)| *f == forwarder) {
            self.draining = None;
        }
        if self.left.as_ref() == Some(&forwarder) {
            self.left = None;
        }
        self.forwarder = Some(forwarder);
    }
}

/// Decides who forwards what in a room, update after update.
#[derive(Clone, Debug)]
pub struct Planner<M> {
    pairs: BTreeMap<Pair<M>, Memory<M>>,
}

impl<M> Default for Planner<M> {
    fn default() -> Self {
        Self {
            pairs: BTreeMap::new(),
        }
    }
}

impl<M: Ord + Clone> Planner<M> {
    /// The plan for `room` at `now`.
    pub fn update(&mut self, now: Instant, room: &Room<M>) -> Plan<M> {
        let watched = room.watched_pairs();
        self.pairs.retain(|pair, _| watched.contains(pair));
        // Copies every forwarder carries, kept forwarders first.
        let mut loads: BTreeMap<M, Load> = BTreeMap::new();
        let mut needy = Vec::new();
        let mut degraded = Vec::new();
        for pair in watched {
            let bitrate = room.bitrate(&pair.broadcaster);
            let path = room.leg(&pair.broadcaster, &pair.viewer);
            let age = |link: &Link| now.saturating_duration_since(link.since);
            let direct_for = path.filter(|l| l.route == Route::Direct).map(age);
            let relayed_for = path.filter(|l| l.route != Route::Direct).map(age);
            let known = self.pairs.contains_key(&pair);
            let memory = self.pairs.entry(pair.clone()).or_default();
            if let Some((forwarder, until)) = &memory.draining
                && (now >= *until || !room.members.contains_key(forwarder))
            {
                memory.draining = None;
            }
            memory.follow(room.reception(&pair).and_then(|w| w.forwarder.clone()));
            match memory.forwarder.clone() {
                Some(_) if direct_for.is_some_and(|age| age >= DIRECT_FOR) => {
                    self.pairs.remove(&pair);
                }
                Some(forwarder) => {
                    let load = loads.entry(forwarder.clone()).or_default();
                    if room.eligible(&forwarder, &pair, *load) {
                        load.add(bitrate);
                        let delivered = room
                            .reception(&pair)
                            .filter(|w| w.forwarder.as_ref() == Some(&forwarder))
                            .map(|w| w.rate_kbps);
                        match delivered {
                            Some(rate) if rate < whole_stream(bitrate) => {
                                let since = *memory.degraded_since.get_or_insert(now);
                                if now.saturating_duration_since(since) >= DEGRADED_FOR {
                                    degraded.push((pair, forwarder, rate));
                                }
                            }
                            _ => memory.degraded_since = None,
                        }
                    } else {
                        // Leaving, opted out or out of copies: it can keep
                        // forwarding while the viewer moves, if its path
                        // still works.
                        let drain = room.delivers(&forwarder, &pair);
                        memory.leave(forwarder, drain.then(|| now + DRAIN_FOR));
                        if direct_for.is_some() {
                            self.pairs.remove(&pair);
                        } else {
                            needy.push(pair);
                        }
                    }
                }
                None => {
                    let stranded = relayed_for.is_some_and(|age| known || age >= STRANDED_AFTER);
                    if stranded {
                        needy.push(pair);
                    } else {
                        self.pairs.remove(&pair);
                    }
                }
            }
        }

        // The viewer with the fewest possible forwarders chooses first, so
        // the better forwarder of a viewer with several is not the only one
        // another viewer had.
        let mut order: Vec<(usize, Pair<M>)> = needy
            .into_iter()
            .map(|pair| (self.candidates(now, room, &pair, &loads).count(), pair))
            .collect();
        order.sort();
        for (_, pair) in order {
            let best = self
                .candidates(now, room, &pair, &loads)
                .min_by_key(|&forwarder| room.rank(forwarder, &pair))
                .cloned();
            if let Some(forwarder) = best {
                let bitrate = room.bitrate(&pair.broadcaster);
                loads.entry(forwarder.clone()).or_default().add(bitrate);
                self.memory(&pair).take(forwarder);
            }
        }

        // Forwarders under 90% for long enough hand over to a friend that
        // carries more, if one is still free.
        for (pair, current, delivered) in degraded {
            let better = self
                .candidates(now, room, &pair, &loads)
                .filter(|&forwarder| {
                    *forwarder != current && room.capacity(forwarder, &pair) > delivered
                })
                .min_by_key(|&forwarder| room.rank(forwarder, &pair))
                .cloned();
            if let Some(forwarder) = better {
                let bitrate = room.bitrate(&pair.broadcaster);
                loads.entry(current.clone()).or_default().remove(bitrate);
                loads.entry(forwarder.clone()).or_default().add(bitrate);
                let memory = self.memory(&pair);
                memory.leave(current, Some(now + DRAIN_FOR));
                memory.take(forwarder);
            }
        }

        let detours = self
            .pairs
            .iter()
            .map(|(pair, memory)| {
                let detour = Detour {
                    forwarder: memory.forwarder.clone(),
                    draining: memory.draining.clone(),
                };
                (pair.clone(), detour)
            })
            .collect();
        Plan { detours }
    }

    /// `forwarder` refused to forward `pair` when the viewer asked (see
    /// [`Room::can_forward`]), usually because it gave its copy to a viewer
    /// this member has not heard about yet. The next update looks for
    /// another friend, and this one is not asked again for 10 s.
    pub fn refused(&mut self, now: Instant, pair: &Pair<M>, forwarder: &M) {
        let memory = self.memory(pair);
        if memory.forwarder.as_ref() == Some(forwarder) {
            memory.leave(forwarder.clone(), None);
        }
        memory.refused.insert(forwarder.clone(), now + REFUSED_FOR);
    }

    fn memory(&mut self, pair: &Pair<M>) -> &mut Memory<M> {
        self.pairs.entry(pair.clone()).or_default()
    }

    /// Friends that may carry `pair` on top of `loads` and have not just
    /// refused it.
    fn candidates<'a>(
        &'a self,
        now: Instant,
        room: &'a Room<M>,
        pair: &'a Pair<M>,
        loads: &'a BTreeMap<M, Load>,
    ) -> impl Iterator<Item = &'a M> + 'a {
        let memory = self.pairs.get(pair);
        room.candidates(pair, loads)
            .filter(move |&forwarder| memory.is_none_or(|m| !m.refused(forwarder, now)))
    }
}
