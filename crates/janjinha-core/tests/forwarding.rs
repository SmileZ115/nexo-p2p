//! Which friend forwards a broadcast to a viewer stranded on the relay. Some
//! pairs of friends cannot hole-punch, and the relay carries under 1 Mb/s
//! with seconds of delay, while a third friend with direct paths to both
//! carries the whole stream: that friend passes it along.
//!
//! Every scene starts with direct paths between all members (30 ms, 20 Mb/s
//! of goodput), every member forwarding one copy with 20 Mb/s of spare
//! upload, and every broadcast (6 Mb/s) received straight at full rate.

use std::time::{Duration, Instant};

use janjinha_core::{
    forwarding::{Link, Member, Pair, Plan, Planner, Room, Via, Watching},
    route::Route,
};

type Id = &'static str;

/// A 1080p60 broadcast.
const KBPS: u32 = 6_000;
/// What the relay carries to a stranded viewer.
const RELAY_KBPS: u32 = 700;

fn secs(value: u64) -> Duration {
    Duration::from_secs(value)
}

fn pair(broadcaster: Id, viewer: Id) -> Pair<Id> {
    Pair::new(broadcaster, viewer)
}

struct Scene {
    t0: Instant,
    room: Room<Id>,
    planner: Planner<Id>,
}

impl Scene {
    /// A room where every member broadcasts.
    fn new(members: &[Id]) -> Self {
        Self::broadcasting(members, members)
    }

    /// A room where only `broadcasters` broadcast and everyone watches them.
    fn broadcasting(members: &[Id], broadcasters: &[Id]) -> Self {
        let t0 = Instant::now();
        let mut room = Room::default();
        for &id in members {
            let mut member = Member {
                forwards: true,
                spare_upload_kbps: Some(20_000),
                ..Member::default()
            };
            if broadcasters.contains(&id) {
                member.broadcast_kbps = Some(KBPS);
            }
            for &broadcaster in broadcasters.iter().filter(|&&b| b != id) {
                member.watching.insert(broadcaster, straight(KBPS));
            }
            room.members.insert(id, member);
            for &other in members.iter().filter(|&&other| other != id) {
                room.links.insert((id, other), direct_link(t0));
            }
        }
        Self {
            t0,
            room,
            planner: Planner::default(),
        }
    }

    fn member(&mut self, id: Id) -> &mut Member<Id> {
        self.room.members.get_mut(id).expect("member")
    }

    /// Both directions of the connection between `a` and `b`.
    fn connection(&mut self, a: Id, b: Id, update: impl Fn(&mut Link)) {
        for key in [(a, b), (b, a)] {
            update(self.room.links.get_mut(&key).expect("link"));
        }
    }

    /// `a` and `b` lose their direct path at `at`: the connection falls back
    /// to the relay, and each gets the other's broadcast at relay rate.
    fn relay(&mut self, a: Id, b: Id, at: Duration) {
        let since = self.t0 + at;
        self.connection(a, b, |link| {
            *link = Link {
                route: Route::Relay,
                since,
                rtt_ms: Some(8_000),
                goodput_kbps: Some(RELAY_KBPS),
            }
        });
        for (viewer, broadcaster) in [(a, b), (b, a)] {
            if let Some(watching) = self.member(viewer).watching.get_mut(&broadcaster) {
                *watching = straight(RELAY_KBPS);
            }
        }
    }

    fn plan(&mut self, at: Duration) -> Plan<Id> {
        self.planner.update(self.t0 + at, &self.room)
    }
}

fn direct_link(since: Instant) -> Link {
    Link {
        route: Route::Direct,
        since,
        rtt_ms: Some(30),
        goodput_kbps: Some(20_000),
    }
}

/// A broadcast received straight from its broadcaster.
fn straight(rate_kbps: u32) -> Watching<Id> {
    Watching {
        rate_kbps,
        forwarder: None,
    }
}

#[test]
fn a_viewer_on_the_relay_for_less_than_10_s_is_not_stranded_yet() {
    // iroh usually moves a new connection to a direct path within seconds.
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));

    assert_eq!(scene.plan(secs(9)).via(&"A", &"X"), Via::Straight);
    assert_eq!(scene.plan(secs(10)).via(&"A", &"X"), Via::Friend("C"));
}

#[test]
fn a_third_friend_forwards_both_directions_when_it_may_forward_two_copies() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    scene.member("C").max_copies = 2;

    let plan = scene.plan(secs(11));

    assert_eq!(plan.via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(plan.via(&"X", &"A"), Via::Friend("C"));
    assert_eq!(
        plan.forwarded_by(&"C"),
        vec![pair("A", "X"), pair("X", "A")]
    );
    assert_eq!(
        plan.via(&"A", &"C"),
        Via::Straight,
        "C still watches A itself"
    );
}

#[test]
fn a_third_friend_forwards_one_direction_when_it_may_forward_one_copy() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));

    let plan = scene.plan(secs(11));

    assert_eq!(plan.via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(plan.via(&"X", &"A"), Via::Relay, "C has no copy left");
    assert_eq!(plan.forwarded_by(&"C"), vec![pair("A", "X")]);
}

#[test]
fn a_second_copy_needs_upload_for_both() {
    // 10 Mb/s of spare upload carries one 6 Mb/s copy with 20% headroom, not two.
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    scene.member("C").max_copies = 2;
    scene.member("C").spare_upload_kbps = Some(10_000);

    let plan = scene.plan(secs(11));

    assert_eq!(plan.via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(plan.via(&"X", &"A"), Via::Relay);
}

#[test]
fn a_stranded_pair_with_no_friend_able_to_forward_stays_on_the_relay() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    scene.member("C").forwards = false;

    let plan = scene.plan(secs(11));

    assert_eq!(plan.via(&"A", &"X"), Via::Relay);
    assert_eq!(plan.via(&"X", &"A"), Via::Relay);
    assert_eq!(plan.via(&"A", &"C"), Via::Straight);
}

#[test]
fn two_friends_alone_on_the_relay_stay_there() {
    let mut scene = Scene::new(&["A", "X"]);
    scene.relay("A", "X", secs(0));

    assert_eq!(scene.plan(secs(30)).via(&"A", &"X"), Via::Relay);
}
