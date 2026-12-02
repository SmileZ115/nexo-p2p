//! What this machine's network means for direct connections, and what the
//! user can change: native IPv6 makes a direct path to friends with IPv6
//! nearly certain, a Teredo or 6to4 tunnel does not count, and a router that
//! gives every destination a different port ("hard" NAT) needs IPv6 or a
//! forwarded port to reach friends behind similar routers.

use std::net::Ipv6Addr;

use janjinha_core::network::{Advice, Ipv6Access, NatKind, NetFacts, advice};

const NATIVE: Ipv6Addr = Ipv6Addr::new(0x2804, 0x14d, 0x5c5b, 0x8a00, 0, 0, 0, 1);
const TEREDO: Ipv6Addr = Ipv6Addr::new(0x2001, 0, 0x4136, 0xe378, 0x8000, 0x63bf, 0x3fff, 0xfdd2);
const SIX_TO_FOUR: Ipv6Addr = Ipv6Addr::new(0x2002, 0xc0a8, 0x0f05, 0, 0, 0, 0, 1);
const LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x3456, 0x0ac9, 0, 1);
const UNIQUE_LOCAL: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);

fn facts(local_v6: &[Ipv6Addr]) -> NetFacts {
    NetFacts {
        udp_v4: true,
        udp_v6: false,
        mapping_varies_v4: Some(false),
        local_v6: local_v6.to_vec(),
        port_v4: Some(51_000),
    }
}

#[test]
fn a_machine_with_only_teredo_is_told_to_turn_on_the_routers_ipv6() {
    let teredo = facts(&[TEREDO, LINK_LOCAL]);
    assert_eq!(teredo.ipv6(), Ipv6Access::TunnelOnly);
    assert_eq!(advice(&teredo), vec![Advice::TurnOnRouterIpv6]);
}

#[test]
fn a_6to4_tunnel_is_not_native_ipv6_either() {
    assert_eq!(facts(&[SIX_TO_FOUR]).ipv6(), Ipv6Access::TunnelOnly);
}

#[test]
fn native_ipv6_needs_no_advice() {
    let native = NetFacts {
        udp_v6: true,
        ..facts(&[NATIVE, TEREDO, LINK_LOCAL])
    };
    assert_eq!(native.ipv6(), Ipv6Access::Native);
    assert_eq!(advice(&native), vec![]);
}

#[test]
fn link_local_and_unique_local_addresses_are_no_ipv6_to_the_internet() {
    let none = facts(&[LINK_LOCAL, UNIQUE_LOCAL]);
    assert_eq!(none.ipv6(), Ipv6Access::None);
    assert_eq!(advice(&none), vec![Advice::AskForIpv6]);
}

#[test]
fn a_hard_nat_without_ipv6_should_forward_the_media_port() {
    let hard = NetFacts {
        mapping_varies_v4: Some(true),
        ..facts(&[TEREDO])
    };
    assert_eq!(hard.nat(), NatKind::Hard);
    assert_eq!(
        advice(&hard),
        vec![Advice::TurnOnRouterIpv6, Advice::ForwardPort(51_000)]
    );
}

#[test]
fn a_hard_nat_with_native_ipv6_needs_no_forwarded_port() {
    let hard = NetFacts {
        udp_v6: true,
        mapping_varies_v4: Some(true),
        ..facts(&[NATIVE])
    };
    assert_eq!(advice(&hard), vec![]);
}

#[test]
fn an_unmeasured_nat_gets_no_port_advice() {
    let unknown = NetFacts {
        mapping_varies_v4: None,
        ..facts(&[TEREDO])
    };
    assert_eq!(unknown.nat(), NatKind::Unknown);
    assert_eq!(advice(&unknown), vec![Advice::TurnOnRouterIpv6]);
}

#[test]
fn blocked_udp_is_the_only_advice_that_matters() {
    let blocked = NetFacts {
        udp_v4: false,
        udp_v6: false,
        ..facts(&[TEREDO])
    };
    assert_eq!(advice(&blocked), vec![Advice::UdpBlocked]);
}
