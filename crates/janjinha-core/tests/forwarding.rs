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
    forwarding::{Link, Member, Pair, Plan, Planner, Refusal, Room, Via, Watching},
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
                leaving: false,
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

    /// `a` and `b` get a direct path again at `at`.
    fn direct(&mut self, a: Id, b: Id, at: Duration) {
        let since = self.t0 + at;
        self.connection(a, b, |link| *link = direct_link(since));
    }

    fn rtt(&mut self, a: Id, b: Id, rtt_ms: u32) {
        self.connection(a, b, |link| link.rtt_ms = Some(rtt_ms));
    }

    /// What `from` can deliver to `to`.
    fn goodput(&mut self, from: Id, to: Id, kbps: u32) {
        let link = self.room.links.get_mut(&(from, to)).expect("link");
        link.goodput_kbps = Some(kbps);
    }

    /// `viewer` gets `broadcaster`'s stream at `rate_kbps`, through
    /// `forwarder` or straight.
    fn receives(&mut self, viewer: Id, broadcaster: Id, rate_kbps: u32, forwarder: Option<Id>) {
        let watching = Watching {
            rate_kbps,
            forwarder,
        };
        self.member(viewer).watching.insert(broadcaster, watching);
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

#[test]
fn the_friend_that_carries_the_most_forwards_then_the_shortest_detour() {
    let mut scene = Scene::broadcasting(&["B", "C", "D", "E", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    // C is closest but gets B's stream at half rate.
    scene.receives("C", "B", 3_000, None);
    scene.rtt("B", "C", 5);
    scene.rtt("C", "V", 5);
    // D's uplink to V carries only 2.5 Mb/s.
    scene.goodput("D", "V", 2_500);
    scene.rtt("B", "D", 6);
    scene.rtt("D", "V", 6);
    // E carries everything, over a 20 ms detour; the defaults give 60 ms.
    scene.rtt("B", "E", 10);
    scene.rtt("E", "V", 10);

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("E"));

    let mut without_e = Scene {
        planner: Planner::default(),
        ..scene
    };
    without_e.member("E").forwards = false;
    assert_eq!(
        without_e.plan(secs(11)).via(&"B", &"V"),
        Via::Friend("C"),
        "3 Mb/s beats 2.5 Mb/s, however close D is"
    );
}

#[test]
fn friends_that_both_carry_the_whole_stream_are_ranked_by_the_detour() {
    // 5.6 vs 6 Mb/s received is noise, not a reason to add 40 ms.
    let mut scene = Scene::broadcasting(&["B", "C", "D", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.receives("D", "B", 5_600, None);
    scene.rtt("B", "D", 10);
    scene.rtt("D", "V", 10);

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("D"));
}

#[test]
fn a_wired_desktop_beats_a_wifi_laptop_with_little_upload() {
    let mut scene = Scene::broadcasting(&["B", "L", "V", "W"], &["B"]);
    scene.relay("B", "V", secs(0));
    // The laptop is closer, but 4 Mb/s of upload cannot carry 1.2x 6 Mb/s.
    scene.member("L").spare_upload_kbps = Some(4_000);
    scene.rtt("B", "L", 10);
    scene.rtt("L", "V", 10);
    scene.member("W").spare_upload_kbps = Some(50_000);

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("W"));
}

#[test]
fn a_friend_whose_upload_was_never_measured_forwards_only_when_no_measured_friend_can() {
    let mut scene = Scene::broadcasting(&["B", "L", "V", "W"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.member("L").spare_upload_kbps = None;
    scene.rtt("B", "L", 10);
    scene.rtt("L", "V", 10);

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("W"));

    let mut without_w = Scene {
        planner: Planner::default(),
        ..scene
    };
    without_w.member("W").forwards = false;
    assert_eq!(
        without_w.plan(secs(11)).via(&"B", &"V"),
        Via::Friend("L"),
        "better than the relay"
    );
}

#[test]
fn a_friend_that_gets_the_broadcast_through_a_forwarder_is_never_chosen() {
    // F was stranded from B too and gets B's stream through G; its own path
    // to B turned direct 5 s ago, so G still forwards. G cannot reach V.
    let mut scene = Scene::broadcasting(&["B", "F", "G", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.relay("G", "V", secs(0));
    scene.relay("B", "F", secs(0));
    scene.direct("B", "F", secs(6));
    scene.receives("F", "B", KBPS, Some("G"));

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Relay);

    scene.receives("F", "B", KBPS, None);
    assert_eq!(scene.plan(secs(16)).via(&"B", &"V"), Via::Friend("F"));
}

#[test]
fn a_friend_with_a_relayed_leg_is_never_chosen() {
    let mut scene = Scene::broadcasting(&["B", "F", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.relay("F", "V", secs(0));

    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Relay);
}

#[test]
fn the_viewer_with_the_fewest_possible_forwarders_is_served_first() {
    // X and Y are both stranded from A. C is the better forwarder for X,
    // but the only one for Y; E reaches X but not Y. One copy each.
    let mut scene = Scene::broadcasting(&["A", "C", "E", "X", "Y"], &["A"]);
    scene.relay("A", "X", secs(0));
    scene.relay("A", "Y", secs(0));
    scene.relay("E", "Y", secs(0));
    scene.rtt("A", "C", 10);
    scene.rtt("C", "X", 10);

    let plan = scene.plan(secs(11));

    assert_eq!(plan.via(&"A", &"Y"), Via::Friend("C"));
    assert_eq!(plan.via(&"A", &"X"), Via::Friend("E"));
}

/// B broadcasts, V is stranded from it, and G (40 ms detour) forwards
/// rather than H (60 ms); V gets B's stream through G at full rate.
fn forwarded_by_g() -> Scene {
    let mut scene = Scene::broadcasting(&["B", "G", "H", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.rtt("B", "G", 20);
    scene.rtt("G", "V", 20);
    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("G"));
    scene.receives("V", "B", KBPS, Some("G"));
    scene
}

#[test]
fn a_healthy_forwarder_is_kept_when_a_similar_friend_looks_better() {
    let mut scene = forwarded_by_g();

    for s in 12..60 {
        // Every other sample H has the shorter detour, and from 30 s G
        // delivers under 90% of the stream for 9 s.
        let (g, h) = if s % 2 == 0 { (35, 15) } else { (15, 35) };
        scene.rtt("B", "G", g);
        scene.rtt("G", "V", g);
        scene.rtt("B", "H", h);
        scene.rtt("H", "V", h);
        let delivered = if (30..39).contains(&s) { 5_000 } else { KBPS };
        scene.receives("V", "B", delivered, Some("G"));

        assert_eq!(
            scene.plan(secs(s)).via(&"B", &"V"),
            Via::Friend("G"),
            "at {s} s"
        );
    }
}

#[test]
fn a_forwarder_under_90_percent_for_10_s_hands_over_to_a_friend_that_carries_more() {
    let mut scene = forwarded_by_g();
    scene.receives("V", "B", 4_000, Some("G"));

    for s in 20..30 {
        assert_eq!(
            scene.plan(secs(s)).via(&"B", &"V"),
            Via::Friend("G"),
            "at {s} s"
        );
    }
    let plan = scene.plan(secs(30));

    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert_eq!(
        plan.draining(&"B", &"V"),
        Some(&("G", scene.t0 + secs(35))),
        "G keeps forwarding while V switches"
    );
}

#[test]
fn a_slow_forwarder_is_kept_when_no_friend_carries_more() {
    let mut scene = forwarded_by_g();
    scene.receives("V", "B", 4_000, Some("G"));
    scene.receives("H", "B", 3_500, None);

    for s in 20..60 {
        assert_eq!(
            scene.plan(secs(s)).via(&"B", &"V"),
            Via::Friend("G"),
            "at {s} s"
        );
    }
}

#[test]
fn a_departing_forwarder_keeps_forwarding_for_5_s_while_the_next_takes_over() {
    let mut scene = forwarded_by_g();
    scene.member("G").leaving = true;

    let plan = scene.plan(secs(20));
    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert_eq!(plan.draining(&"B", &"V"), Some(&("G", scene.t0 + secs(25))));
    assert_eq!(plan.forwarded_by(&"G"), vec![pair("B", "V")]);

    let plan = scene.plan(secs(24));
    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert!(plan.draining(&"B", &"V").is_some());

    let plan = scene.plan(secs(25));
    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert_eq!(plan.draining(&"B", &"V"), None);
    assert_eq!(plan.forwarded_by(&"G"), vec![]);
}

#[test]
fn a_departing_forwarder_with_no_successor_hands_the_viewer_back_to_the_relay() {
    let mut scene = forwarded_by_g();
    scene.member("H").forwards = false;
    scene.member("G").leaving = true;

    let plan = scene.plan(secs(20));
    assert_eq!(plan.via(&"B", &"V"), Via::Relay);
    assert_eq!(plan.draining(&"B", &"V"), Some(&("G", scene.t0 + secs(25))));

    let plan = scene.plan(secs(25));
    assert_eq!(plan.via(&"B", &"V"), Via::Relay);
    assert_eq!(plan.draining(&"B", &"V"), None);
}

#[test]
fn a_forwarder_that_vanishes_is_replaced_at_once() {
    let mut scene = forwarded_by_g();
    scene.room.members.remove("G");

    let plan = scene.plan(secs(20));

    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert_eq!(plan.draining(&"B", &"V"), None, "nothing left to drain");
}

#[test]
fn a_forwarder_whose_leg_turns_relay_is_replaced_at_once() {
    let mut scene = forwarded_by_g();
    scene.relay("G", "V", secs(20));

    let plan = scene.plan(secs(20));

    assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"));
    assert_eq!(plan.draining(&"B", &"V"), None, "a relayed leg is no help");
}

#[test]
fn forwarding_ends_once_the_pair_has_been_direct_for_10_s() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    assert_eq!(scene.plan(secs(11)).via(&"A", &"X"), Via::Friend("C"));
    scene.direct("A", "X", secs(20));

    let plan = scene.plan(secs(21));
    assert_eq!(plan.via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(
        plan.via(&"X", &"A"),
        Via::Straight,
        "nothing to wait for on the relay"
    );
    assert_eq!(scene.plan(secs(29)).via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(scene.plan(secs(30)).via(&"A", &"X"), Via::Straight);
}

#[test]
fn a_path_that_turns_direct_only_briefly_keeps_its_forwarder() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    assert_eq!(scene.plan(secs(11)).via(&"A", &"X"), Via::Friend("C"));
    scene.direct("A", "X", secs(20));
    assert_eq!(scene.plan(secs(25)).via(&"A", &"X"), Via::Friend("C"));
    scene.relay("A", "X", secs(26));

    assert_eq!(scene.plan(secs(26)).via(&"A", &"X"), Via::Friend("C"));
    assert_eq!(scene.plan(secs(40)).via(&"A", &"X"), Via::Friend("C"));
}

// Who decides: the stranded viewer acts on its plan by asking the friend it
// names, and that friend admits the copy with `Room::can_forward`. Plans
// are deterministic, so the friend can expect who will ask.

#[test]
fn members_holding_the_same_room_compute_the_same_plan() {
    let mut scene = Scene::new(&["A", "B", "C", "D", "E", "F"]);
    scene.relay("A", "B", secs(0));
    scene.relay("A", "C", secs(0));
    scene.relay("D", "E", secs(0));
    scene.member("F").max_copies = 3;
    scene.member("F").spare_upload_kbps = Some(40_000);
    let at = scene.t0 + secs(11);

    let plans: Vec<_> = (0..6)
        .map(|_| Planner::default().update(at, &scene.room))
        .collect();

    assert!(plans.windows(2).all(|two| two[0] == two[1]));
    assert_eq!(plans[0].detours.len(), 6);
    assert!(
        plans[0].detours.values().all(|d| d.forwarder.is_some()),
        "{plans:?}"
    );
}

#[test]
fn a_member_that_joins_late_keeps_the_forwarders_the_room_already_uses() {
    let mut scene = forwarded_by_g();
    // H now has the shorter detour, but G is doing fine.
    scene.rtt("B", "H", 5);
    scene.rtt("H", "V", 5);

    let mut newcomer = Planner::default();
    let plan = newcomer.update(scene.t0 + secs(20), &scene.room);

    assert_eq!(plan.via(&"B", &"V"), Via::Friend("G"));
}

#[test]
fn the_plan_follows_the_forwarder_the_viewer_actually_uses() {
    // The viewer decides: whatever moved it to H, H is its forwarder now.
    let mut scene = forwarded_by_g();
    scene.receives("V", "B", KBPS, Some("H"));

    assert_eq!(scene.plan(secs(20)).via(&"B", &"V"), Via::Friend("H"));
}

#[test]
fn a_viewer_still_reported_on_its_old_forwarder_is_not_sent_back() {
    let mut scene = forwarded_by_g();
    scene.receives("V", "B", 4_000, Some("G"));
    for s in 20..30 {
        scene.plan(secs(s));
    }
    assert_eq!(scene.plan(secs(30)).via(&"B", &"V"), Via::Friend("H"));

    // V's report still names G while it switches and the report travels.
    for s in 31..40 {
        let plan = scene.plan(secs(s));
        assert_eq!(plan.via(&"B", &"V"), Via::Friend("H"), "at {s} s");
        let draining = plan.draining(&"B", &"V").is_some();
        assert_eq!(draining, s < 35, "G drains until 35 s, at {s} s");
    }
}

#[test]
fn a_friend_asked_to_forward_checks_it_still_can() {
    let mut scene = Scene::new(&["A", "C", "X"]);
    scene.relay("A", "X", secs(0));
    let (a_to_x, x_to_a) = (pair("A", "X"), pair("X", "A"));
    let serving_a_to_x = [pair("A", "X")];

    assert_eq!(scene.room.can_forward(&"C", &a_to_x, &[]), Ok(()));
    assert_eq!(
        scene.room.can_forward(&"C", &a_to_x, &serving_a_to_x),
        Ok(()),
        "the same viewer asking again"
    );
    assert_eq!(
        scene.room.can_forward(&"C", &x_to_a, &serving_a_to_x),
        Err(Refusal::NoCopyLeft)
    );
    assert_eq!(
        scene.room.can_forward(&"X", &a_to_x, &[]),
        Err(Refusal::NotAThirdFriend)
    );

    scene.member("C").max_copies = 2;
    scene.member("C").spare_upload_kbps = Some(10_000);
    assert_eq!(
        scene.room.can_forward(&"C", &x_to_a, &serving_a_to_x),
        Err(Refusal::NotEnoughUpload)
    );

    scene.member("C").leaving = true;
    assert_eq!(
        scene.room.can_forward(&"C", &a_to_x, &[]),
        Err(Refusal::NotForwarding)
    );
}

#[test]
fn a_friend_refuses_over_a_relayed_leg_or_a_forwarded_stream() {
    let mut scene = Scene::broadcasting(&["B", "F", "G", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    scene.relay("G", "V", secs(0));
    scene.receives("F", "B", KBPS, Some("G"));
    let b_to_v = pair("B", "V");

    assert_eq!(
        scene.room.can_forward(&"G", &b_to_v, &[]),
        Err(Refusal::RelayedLeg)
    );
    assert_eq!(
        scene.room.can_forward(&"F", &b_to_v, &[]),
        Err(Refusal::NotStraight)
    );
}

#[test]
fn a_viewer_refused_by_its_forwarder_asks_the_next_friend() {
    let mut scene = forwarded_by_g();
    // G gave its copy to another viewer this member has not heard about.
    scene
        .planner
        .refused(scene.t0 + secs(12), &pair("B", "V"), &"G");

    assert_eq!(scene.plan(secs(12)).via(&"B", &"V"), Via::Friend("H"));
}

#[test]
fn a_viewer_refused_by_its_only_friend_asks_again_after_10_s() {
    let mut scene = Scene::broadcasting(&["B", "G", "V"], &["B"]);
    scene.relay("B", "V", secs(0));
    assert_eq!(scene.plan(secs(11)).via(&"B", &"V"), Via::Friend("G"));
    scene
        .planner
        .refused(scene.t0 + secs(11), &pair("B", "V"), &"G");

    assert_eq!(scene.plan(secs(12)).via(&"B", &"V"), Via::Relay);
    assert_eq!(scene.plan(secs(20)).via(&"B", &"V"), Via::Relay);
    assert_eq!(scene.plan(secs(21)).via(&"B", &"V"), Via::Friend("G"));
}
