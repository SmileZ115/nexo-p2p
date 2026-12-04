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
//!
//! A forwarded port is also what makes a machine reachable by every friend:
//! two routers that both filter what comes in can still punch through each
//! other, but a friend whose router lets nothing in only connects to friends
//! whose port is open. Iroh asks the router to open the media port over UPnP
//! (and PCP/NAT-PMP), which only works when UPnP is on. A router whose own
//! Internet address is private sits behind another router, and one in the
//! shared range 100.64.0.0/10 behind the provider's CGNAT: a forward on that
//! router does not reach the Internet.

use std::net::{Ipv4Addr, Ipv6Addr};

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
    /// The public IPv4 address the relays see this machine at.
    pub public_v4: Option<Ipv4Addr>,
    /// What the router answered over UPnP; `None` until asked.
    pub router: Option<Router>,
}

/// What the router in front of this machine says about itself over UPnP.
/// `Router::default()` is a router that does not answer UPnP.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Router {
    /// It answers UPnP, so iroh can ask it to open the media port.
    pub upnp: bool,
    /// Its own Internet-side (WAN) address, as it reports it.
    pub wan_v4: Option<Ipv4Addr>,
    /// It lists a UDP forward of the media port to this machine.
    pub media_port_open: bool,
}

/// Whether friends can reach the media port without this machine sending
/// to them first. Friends tell each other these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortMapping {
    /// The router forwards the media port to this machine.
    Open,
    /// The router answers UPnP but has not opened the media port.
    Refused,
    /// The router does not answer UPnP.
    Off,
    /// Not asked yet, or a value this version does not know.
    #[serde(other)]
    Unknown,
}

/// What stands between the router and the Internet. Friends tell each
/// other these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Upstream {
    /// Nothing: the router holds the public address the relays see.
    Public,
    /// The provider's carrier-grade NAT.
    Cgnat,
    /// Another router, usually the provider's modem in router mode.
    DoubleNat,
    /// Not asked yet, the router did not say, or a value this version does
    /// not know.
    #[serde(other)]
    Unknown,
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
    /// The provider's CGNAT is in front of the router: only a public IPv4
    /// address (or IPv6) from the provider opens a port to friends.
    AskForPublicIpv4,
    /// Another router is in front of this one: put the provider's modem in
    /// bridge mode, so a single router holds the public address.
    BridgeModem,
    /// The router does not answer UPnP: turn it on (Janjinha then opens the
    /// port itself) or forward this UDP port to this machine.
    TurnOnUpnp(u16),
    /// A hard NAT without native IPv6, or UPnP that did not open the port:
    /// forward this UDP port to this machine.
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

    pub fn port_mapping(&self) -> PortMapping {
        match &self.router {
            None => PortMapping::Unknown,
            Some(router) if !router.upnp => PortMapping::Off,
            Some(router) if router.media_port_open => PortMapping::Open,
            Some(_) => PortMapping::Refused,
        }
    }

    pub fn upstream(&self) -> Upstream {
        let Some(wan) = self.router.as_ref().and_then(|router| router.wan_v4) else {
            return Upstream::Unknown;
        };
        if shared(wan) {
            Upstream::Cgnat
        } else if wan.is_private() {
            Upstream::DoubleNat
        } else if Some(wan) == self.public_v4 {
            Upstream::Public
        } else {
            // A VPN on this machine, a router with two connections, or a
            // router that did not get an address yet.
            Upstream::Unknown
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
    // A forward on this router does not get past a NAT in front of it.
    match facts.upstream() {
        Upstream::Cgnat => advice.push(Advice::AskForPublicIpv4),
        Upstream::DoubleNat => advice.push(Advice::BridgeModem),
        Upstream::Public | Upstream::Unknown => {
            if let Some(port) = port_advice(facts, ipv6) {
                advice.push(port);
            }
        }
    }
    advice
}

fn port_advice(facts: &NetFacts, ipv6: Ipv6Access) -> Option<Advice> {
    let port = facts.port_v4?;
    match facts.port_mapping() {
        PortMapping::Open => None,
        // Friends without IPv6 need the port even when this machine has it.
        PortMapping::Off => Some(Advice::TurnOnUpnp(port)),
        PortMapping::Refused => Some(Advice::ForwardPort(port)),
        PortMapping::Unknown => (facts.nat() == NatKind::Hard && ipv6 != Ipv6Access::Native)
            .then_some(Advice::ForwardPort(port)),
    }
}

/// The shared address space 100.64.0.0/10, for carrier-grade NAT (RFC 6598).
fn shared(addr: Ipv4Addr) -> bool {
    let [first, second, ..] = addr.octets();
    first == 100 && second & 0xc0 == 64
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
