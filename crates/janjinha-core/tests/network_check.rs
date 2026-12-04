//! What this machine's network means for direct connections, and what the
//! user can change: native IPv6 makes a direct path to friends with IPv6
//! nearly certain, a Teredo or 6to4 tunnel does not count, and a router that
//! gives every destination a different port ("hard" NAT) needs IPv6 or a
//! forwarded port to reach friends behind similar routers.
//!
//! A router that forwards the media port (UPnP, or a forward made by hand)
//! lets friends behind any router reach this machine, so it is the one fix
//! that helps every pair; a provider's CGNAT or a second router in front
//! makes that forward useless.

use std::net::{Ipv4Addr, Ipv6Addr};

use janjinha_core::network::{
    Advice, Ipv6Access, NatKind, NetFacts, PortMapping, Router, Upstream, advice,
};

const NATIVE: Ipv6Addr = Ipv6Addr::new(0x2804, 0x14d, 0x5c5b, 0x8a00, 0, 0, 0, 1);
const TEREDO: Ipv6Addr = Ipv6Addr::new(0x2001, 0, 0x4136, 0xe378, 0x8000, 0x63bf, 0x3fff, 0xfdd2);
const SIX_TO_FOUR: Ipv6Addr = Ipv6Addr::new(0x2002, 0xc0a8, 0x0f05, 0, 0, 0, 0, 1);
const LINK_LOCAL: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0x3456, 0x0ac9, 0, 1);
const UNIQUE_LOCAL: Ipv6Addr = Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);

const PUBLIC: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 7);

fn facts(local_v6: &[Ipv6Addr]) -> NetFacts {
    NetFacts {
        udp_v4: true,
        udp_v6: false,
        mapping_varies_v4: Some(false),
        local_v6: local_v6.to_vec(),
        port_v4: Some(51_000),
        public_v4: Some(PUBLIC),
        router: None,
    }
}

/// A Teredo-only machine behind a router that answered UPnP.
fn behind(router: Router) -> NetFacts {
    NetFacts {
        router: Some(router),
        ..facts(&[TEREDO])
    }
}

fn upnp(wan_v4: Ipv4Addr, media_port_open: bool) -> Router {
    Router {
        upnp: true,
        wan_v4: Some(wan_v4),
        media_port_open,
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

#[test]
fn a_router_not_asked_yet_says_nothing_about_ports_or_the_provider() {
    let unasked = facts(&[TEREDO]);
    assert_eq!(unasked.port_mapping(), PortMapping::Unknown);
    assert_eq!(unasked.upstream(), Upstream::Unknown);
    assert_eq!(advice(&unasked), vec![Advice::TurnOnRouterIpv6]);
}

#[test]
fn a_router_that_forwards_the_media_port_needs_no_port_advice() {
    let open = behind(upnp(PUBLIC, true));
    assert_eq!(open.port_mapping(), PortMapping::Open);
    assert_eq!(open.upstream(), Upstream::Public);
    assert_eq!(advice(&open), vec![Advice::TurnOnRouterIpv6]);
}

#[test]
fn a_router_without_upnp_is_told_to_turn_it_on_even_with_an_easy_nat() {
    let off = behind(Router::default());
    assert_eq!(off.nat(), NatKind::Easy);
    assert_eq!(off.port_mapping(), PortMapping::Off);
    assert_eq!(off.upstream(), Upstream::Unknown);
    assert_eq!(
        advice(&off),
        vec![Advice::TurnOnRouterIpv6, Advice::TurnOnUpnp(51_000)]
    );
}

#[test]
fn friends_without_ipv6_still_need_the_port_of_a_machine_with_native_ipv6() {
    let off = NetFacts {
        udp_v6: true,
        router: Some(Router::default()),
        ..facts(&[NATIVE])
    };
    assert_eq!(advice(&off), vec![Advice::TurnOnUpnp(51_000)]);
}

#[test]
fn a_router_whose_upnp_did_not_open_the_port_should_forward_it_by_hand() {
    let refused = behind(upnp(PUBLIC, false));
    assert_eq!(refused.port_mapping(), PortMapping::Refused);
    assert_eq!(
        advice(&refused),
        vec![Advice::TurnOnRouterIpv6, Advice::ForwardPort(51_000)]
    );
}

#[test]
fn a_hard_nat_whose_router_forwards_the_port_needs_nothing_more() {
    let hard = NetFacts {
        mapping_varies_v4: Some(true),
        ..behind(upnp(PUBLIC, true))
    };
    assert_eq!(advice(&hard), vec![Advice::TurnOnRouterIpv6]);
}

#[test]
fn a_router_address_in_the_shared_range_is_the_providers_cgnat() {
    for wan in [Ipv4Addr::new(100, 64, 0, 1), Ipv4Addr::new(100, 127, 255, 254)] {
        let cgnat = behind(upnp(wan, true));
        assert_eq!(cgnat.upstream(), Upstream::Cgnat, "{wan}");
        // No forward on the router gets past the provider's NAT.
        assert_eq!(
            advice(&cgnat),
            vec![Advice::TurnOnRouterIpv6, Advice::AskForPublicIpv4],
            "{wan}"
        );
    }
    let next_to_it = behind(upnp(Ipv4Addr::new(100, 128, 0, 1), true));
    assert_ne!(next_to_it.upstream(), Upstream::Cgnat);
}

#[test]
fn a_private_router_address_means_another_router_in_front() {
    for wan in [
        Ipv4Addr::new(192, 168, 1, 10),
        Ipv4Addr::new(10, 0, 0, 2),
        Ipv4Addr::new(172, 16, 5, 1),
    ] {
        let double = behind(upnp(wan, true));
        assert_eq!(double.upstream(), Upstream::DoubleNat, "{wan}");
        assert_eq!(
            advice(&double),
            vec![Advice::TurnOnRouterIpv6, Advice::BridgeModem],
            "{wan}"
        );
    }
}

#[test]
fn a_public_router_address_the_relays_do_not_see_is_not_called_cgnat() {
    // A VPN on this machine, or a router with two connections.
    let elsewhere = behind(upnp(Ipv4Addr::new(198, 51, 100, 20), true));
    assert_eq!(elsewhere.upstream(), Upstream::Unknown);
    assert_eq!(advice(&elsewhere), vec![Advice::TurnOnRouterIpv6]);
}
