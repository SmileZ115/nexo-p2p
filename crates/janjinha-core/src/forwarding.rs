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

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::route::Route;

/// How long a viewer may get a broadcast over the relay (or not at all)
/// before it counts as stranded. iroh usually moves a new connection to a
/// direct path within a few seconds of connecting.
const STRANDED_AFTER: Duration = Duration::from_secs(10);
/// Copies a member forwards at once unless it allows more.
pub const DEFAULT_COPIES: u32 = 1;

/// What member `from` sees of its connection to member `to`. A QUIC
/// connection takes one path both ways, so either end's report gives the
/// route of the pair; goodput is the one direction `from → to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Link {
    pub route: Route,
    /// Since when the connection has been on `route` (for `Unknown`: since
    /// when `from` has been trying to connect).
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
    /// What its own broadcast produces now; `None` when not broadcasting.
    pub broadcast_kbps: Option<u32>,
    /// The broadcasts it is subscribed to, by broadcaster.
    pub watching: BTreeMap<M, Watching<M>>,
    /// The user lets it forward friends' broadcasts.
    pub forwards: bool,
    /// Most copies it forwards at once.
    pub max_copies: u32,
    /// Upload left after its own broadcast, not counting the copies it
    /// forwards (so it does not change when forwarding starts); `None`
    /// until measured.
    pub spare_upload_kbps: Option<u32>,
}

impl<M> Default for Member<M> {
    fn default() -> Self {
        Self {
            broadcast_kbps: None,
            watching: BTreeMap::new(),
            forwards: false,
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
}

/// Who forwards what, for every pair that is stranded or forwarded. Pairs
/// not listed get their broadcast straight from the broadcaster.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan<M> {
    pub detours: BTreeMap<Pair<M>, Detour<M>>,
}

impl<M: Ord + Clone> Plan<M> {
    pub fn via(&self, broadcaster: &M, viewer: &M) -> Via<M> {
        match self
            .detours
            .get(&Pair::new(broadcaster.clone(), viewer.clone()))
        {
            None => Via::Straight,
            Some(Detour {
                forwarder: Some(forwarder),
            }) => Via::Friend(forwarder.clone()),
            Some(_) => Via::Relay,
        }
    }

    /// The pairs `member` forwards.
    pub fn forwarded_by(&self, member: &M) -> Vec<Pair<M>> {
        self.detours
            .iter()
            .filter(|(_, detour)| detour.forwarder.as_ref() == Some(member))
            .map(|(pair, _)| pair.clone())
            .collect()
    }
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

    /// Whether `forwarder` may carry `pair` on top of `load`.
    fn eligible(&self, forwarder: &M, pair: &Pair<M>, load: Load) -> bool {
        if *forwarder == pair.broadcaster || *forwarder == pair.viewer {
            return false;
        }
        let Some(member) = self.members.get(forwarder) else {
            return false;
        };
        let bitrate = u64::from(self.bitrate(&pair.broadcaster));
        member.forwards
            && self.direct(&pair.broadcaster, forwarder)
            && self.direct(forwarder, &pair.viewer)
            && self.straight(forwarder, &pair.broadcaster)
            && load.copies < member.max_copies
            && member
                .spare_upload_kbps
                .is_none_or(|spare| u64::from(spare) * 5 >= (load.kbps + bitrate) * 6)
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

/// Decides who forwards what in a room, update after update.
#[derive(Clone, Debug)]
pub struct Planner<M> {
    _members: std::marker::PhantomData<M>,
}

impl<M> Default for Planner<M> {
    fn default() -> Self {
        Self {
            _members: std::marker::PhantomData,
        }
    }
}

impl<M: Ord + Clone> Planner<M> {
    /// The plan for `room` at `now`.
    pub fn update(&mut self, now: Instant, room: &Room<M>) -> Plan<M> {
        let mut loads: BTreeMap<M, Load> = BTreeMap::new();
        let stranded = room.watched_pairs().into_iter().filter(|pair| {
            room.leg(&pair.broadcaster, &pair.viewer)
                .is_some_and(|link| {
                    link.route != Route::Direct
                        && now.saturating_duration_since(link.since) >= STRANDED_AFTER
                })
        });
        // The viewer with the fewest possible forwarders chooses first, so
        // the better forwarder of a viewer with several is not the only one
        // another viewer had.
        let mut order: Vec<(usize, Pair<M>)> = stranded
            .map(|pair| (room.candidates(&pair, &loads).count(), pair))
            .collect();
        order.sort();
        let mut detours = BTreeMap::new();
        for (_, pair) in order {
            let forwarder = room
                .candidates(&pair, &loads)
                .min_by_key(|&forwarder| room.rank(forwarder, &pair))
                .cloned();
            if let Some(forwarder) = &forwarder {
                loads
                    .entry(forwarder.clone())
                    .or_default()
                    .add(room.bitrate(&pair.broadcaster));
            }
            detours.insert(pair, Detour { forwarder });
        }
        Plan { detours }
    }
}
