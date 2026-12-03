//! What this machine's network means for direct connections to friends, and
//! what the user can change about it.
//!
//! Native IPv6 on both ends leaves only firewalls between two friends, which
//! open when both send at once, so a direct path is nearly certain. A Teredo
//! or 6to4 tunnel is not native IPv6: Windows adds Teredo when the router
//! hands out no IPv6, which in Brazil usually means the router's WAN is set
//! to IPv4 only. On IPv4, a router that gives every destination a different
//! public port (a "hard" NAT) defeats hole punching towards friends behind
//! similar routers; a forwarded port gives friends an address that works.

use std::net::Ipv6Addr;

use serde::{Deserialize, Serialize};

/// What the network probe and the interfaces say about this machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetFacts {
    /// A UDP round trip to the relay's address discovery worked over IPv4.
    pub udp_v4: bool,
    /// The same over IPv6.
    pub udp_v6: bool,
    /// Whether the router reported a different public IPv4 port per
    /// destination; `None` until measured.
    pub mapping_varies_v4: Option<bool>,
    /// IPv6 addresses on this machine's interfaces.
    pub local_v6: Vec<Ipv6Addr>,
    /// The media endpoint's IPv4 UDP port, the one a user could forward.
    pub port_v4: Option<u16>,
}

/// Friends tell each other these, so a value this version does not know
/// reads as `None` (and `NatKind::Unknown`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ipv6Access {
    /// A global address from the provider.
    Native,
    /// Only a Teredo or 6to4 tunnel address.
    TunnelOnly,
    /// No global IPv6 address at all.
    #[serde(other)]
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NatKind {
    /// The router keeps one public port per local port: hole punching works.
    Easy,
    /// A different public port per destination.
    Hard,
    #[serde(other)]
    Unknown,
}

/// Something the user can do for more direct connections.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advice {
    /// UDP does not get out at all: every friend goes through the relay.
    UdpBlocked,
    /// Only a tunnel address: the router's IPv6 is probably switched off.
    TurnOnRouterIpv6,
    /// No IPv6 at all: turn it on in the router, or ask the provider.
    AskForIpv6,
    /// A hard NAT without native IPv6: forward this UDP port to this machine.
    ForwardPort(u16),
}

impl NetFacts {
    pub fn ipv6(&self) -> Ipv6Access {
        if self.local_v6.iter().any(|addr| native(*addr)) {
            Ipv6Access::Native
        } else if self.local_v6.iter().any(|addr| tunnel(*addr)) {
            Ipv6Access::TunnelOnly
        } else {
            Ipv6Access::None
        }
    }

    pub fn nat(&self) -> NatKind {
        match self.mapping_varies_v4 {
            Some(true) => NatKind::Hard,
            Some(false) => NatKind::Easy,
            None => NatKind::Unknown,
        }
    }
}

/// What to tell the user, most useful first.
pub fn advice(facts: &NetFacts) -> Vec<Advice> {
    if !facts.udp_v4 && !facts.udp_v6 {
        return vec![Advice::UdpBlocked];
    }
    let mut advice = Vec::new();
    let ipv6 = facts.ipv6();
    match ipv6 {
        Ipv6Access::Native => {}
        Ipv6Access::TunnelOnly => advice.push(Advice::TurnOnRouterIpv6),
        Ipv6Access::None => advice.push(Advice::AskForIpv6),
    }
    if facts.nat() == NatKind::Hard && ipv6 != Ipv6Access::Native {
        if let Some(port) = facts.port_v4 {
            advice.push(Advice::ForwardPort(port));
        }
    }
    advice
}

/// Teredo (2001::/32) and 6to4 (2002::/16) tunnel IPv6 over IPv4.
fn tunnel(addr: Ipv6Addr) -> bool {
    let [first, second, ..] = addr.segments();
    (first == 0x2001 && second == 0) || first == 0x2002
}

/// A global unicast address (2000::/3) that is not a tunnel.
fn native(addr: Ipv6Addr) -> bool {
    addr.segments()[0] & 0xe000 == 0x2000 && !tunnel(addr)
}
