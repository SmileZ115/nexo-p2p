//! Checks what this machine's network means for direct connections to
//! friends (IPv6, how the router maps ports, whether UDP gets out) and keeps
//! the answer for the settings screen. The decisions live in
//! `janjinha_core::network`; this module gathers the facts from iroh's probe
//! of the media endpoint and from the network interfaces.
//!
//! Each member also tells the room its verdict and the route its media takes
//! to every friend it is connected with, so everyone holds the room's map of
//! who reaches whom directly: the log shows whether failures cluster on one
//! friend, and friend forwarding will pick its forwarders from it.

use std::{collections::HashMap, net::Ipv6Addr, sync::Mutex, time::Duration};

use iroh::{EndpointId, Watcher as _, unstable_net_report::NetReport};
use janjinha_core::{
    network::{Advice, Ipv6Access, NatKind, NetFacts, advice},
    route::Route,
};
use serde::{Deserialize, Serialize};

use crate::{diagnostics::Diagnostics, moq::MediaEndpoint, room::Member};

static FACTS: Mutex<Option<NetFacts>> = Mutex::new(None);

/// The latest facts, `None` until the first probe finishes.
pub fn facts() -> Option<NetFacts> {
    FACTS.lock().unwrap().clone()
}

/// Opens the Internet media endpoint and follows its network probe for as
/// long as the app runs, logging whenever the verdict changes.
pub async fn watch(log: Diagnostics) {
    let extra = crate::room::extra_relays();
    if !extra.is_empty() {
        let urls: Vec<_> = extra.iter().map(ToString::to_string).collect();
        log.info("rede", format_args!("Relays extras · {}", urls.join(", ")));
    }
    for entry in crate::room::invalid_extra_relays() {
        log.warn(
            "rede",
            format_args!("Relay extra ignorado (use https://…) · {entry}"),
        );
    }
    let media = match MediaEndpoint::shared(false, &log).await {
        Ok(media) => media,
        Err(err) => {
            log.warn(
                "rede",
                format_args!("Verificação de rede indisponível · {err:#}"),
            );
            return;
        }
    };
    let mut reports = media.net_report();
    let mut logged = None;
    loop {
        if let Some(report) = reports.get() {
            let facts = gather(&report, media.ports().ipv4);
            let summary = describe(&facts);
            if logged.as_ref() != Some(&summary) {
                log.info("rede", &summary);
                logged = Some(summary);
            }
            *FACTS.lock().unwrap() = Some(facts);
        }
        if reports.updated().await.is_err() {
            return;
        }
    }
}

fn gather(report: &NetReport, port_v4: Option<u16>) -> NetFacts {
    NetFacts {
        udp_v4: report.udp_v4,
        udp_v6: report.udp_v6,
        mapping_varies_v4: report.mapping_varies_by_dest_ipv4,
        local_v6: local_ipv6(),
        port_v4,
    }
}

fn local_ipv6() -> Vec<Ipv6Addr> {
    netdev::get_interfaces()
        .into_iter()
        .flat_map(|interface| interface.ipv6)
        .map(|net| net.addr())
        .collect()
}

/// One log line, without any address: the facts hold none.
fn describe(facts: &NetFacts) -> String {
    let yes_no = |b: bool| if b { "sim" } else { "não" };
    let tips: Vec<_> = advice(facts).into_iter().map(advice_label).collect();
    format!(
        "Conexão direta · UDP IPv4={} · UDP IPv6={} · IPv6={} · NAT={} · porta UDP={} · conselhos={}",
        yes_no(facts.udp_v4),
        yes_no(facts.udp_v6),
        ipv6_label(facts.ipv6()),
        nat_label(facts.nat()),
        facts
            .port_v4
            .map_or_else(|| "—".to_owned(), |p| p.to_string()),
        if tips.is_empty() {
            "nenhum".to_owned()
        } else {
            tips.join(", ")
        },
    )
}

pub fn ipv6_label(access: Ipv6Access) -> &'static str {
    match access {
        Ipv6Access::Native => "nativo",
        Ipv6Access::TunnelOnly => "só túnel (Teredo/6to4)",
        Ipv6Access::None => "nenhum",
    }
}

pub fn nat_label(nat: NatKind) -> &'static str {
    match nat {
        NatKind::Easy => "comum",
        NatKind::Hard => "porta muda por destino",
        NatKind::Unknown => "não medido",
    }
}

fn advice_label(advice: Advice) -> String {
    match advice {
        Advice::UdpBlocked => "UDP bloqueado".to_owned(),
        Advice::TurnOnRouterIpv6 => "ativar IPv6 no roteador".to_owned(),
        Advice::AskForIpv6 => "pedir IPv6".to_owned(),
        Advice::ForwardPort(port) => format!("encaminhar porta UDP {port}"),
    }
}

/// What the settings screen tells the user to do.
pub fn advice_text(advice: Advice) -> String {
    match advice {
        Advice::UdpBlocked => "O UDP não sai desta rede (firewall ou rede corporativa), então \
             toda conexão com amigos passa pelo relay, que é mais lento. Libere o Janjinha no \
             firewall ou use outra rede."
            .to_owned(),
        Advice::TurnOnRouterIpv6 => "Este PC só tem IPv6 por túnel (Teredo), sinal de que o \
             IPv6 do roteador está desligado. Ative o IPv6 no roteador: com IPv6 dos dois \
             lados a conexão com amigos é quase sempre direta."
            .to_owned(),
        Advice::AskForIpv6 => "Este PC não tem IPv6. Ative o IPv6 no roteador ou peça à \
             operadora: com IPv6 dos dois lados a conexão com amigos é quase sempre direta."
            .to_owned(),
        Advice::ForwardPort(port) => format!(
            "Seu roteador usa uma porta diferente para cada destino, o que impede a conexão \
             direta com amigos atrás de roteadores parecidos. Encaminhe a porta UDP {port} \
             para este PC nas configurações do roteador."
        ),
    }
}

/// What one member tells the room about its network.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkReport {
    /// The member's media endpoint: the id friends see on its media
    /// connections, which ties their path reports to this member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<EndpointId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// One entry per friend this member has a media connection with.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<PathReport>,
}

/// The network check's verdict, without any address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub udp: bool,
    pub ipv6: Ipv6Access,
    pub nat: NatKind,
}

/// The route to one friend's media endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathReport {
    pub to: EndpointId,
    pub route: Route,
    /// Rounded to two significant digits, so jitter does not count as news.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u32>,
}

/// How often a report whose routes did not change goes out for new RTTs.
const RTT_REFRESH: Duration = Duration::from_secs(30);

/// This app's report, from its media endpoint (if open) and the latest
/// network check (if done).
pub fn report(media: Option<&MediaEndpoint>, facts: Option<&NetFacts>) -> NetworkReport {
    let mut paths: Vec<_> = media
        .map(MediaEndpoint::paths)
        .unwrap_or_default()
        .into_iter()
        .map(|path| PathReport {
            to: path.remote,
            route: path.route,
            rtt_ms: path.rtt_ms.map(round_rtt),
        })
        .collect();
    paths.sort_by(|a, b| a.to.as_bytes().cmp(b.to.as_bytes()));
    NetworkReport {
        media: media.map(MediaEndpoint::id),
        verdict: facts.map(|facts| Verdict {
            udp: facts.udp_v4 || facts.udp_v6,
            ipv6: facts.ipv6(),
            nat: facts.nat(),
        }),
        paths,
    }
}

fn round_rtt(ms: f64) -> u32 {
    let ms = ms.max(0.0).round() as u32;
    let mut unit = 1;
    while ms / unit >= 100 {
        unit *= 10;
    }
    (ms + unit / 2) / unit * unit
}

/// A new route, endpoint or verdict goes out at once; RTTs alone at most
/// every 30 s.
pub fn worth_publishing(
    last: Option<&NetworkReport>,
    next: &NetworkReport,
    since_last: Duration,
) -> bool {
    let Some(last) = last else { return true };
    if last == next {
        return false;
    }
    let shape = |report: &NetworkReport| {
        (
            report.media,
            report.verdict,
            report
                .paths
                .iter()
                .map(|path| (path.to, path.route))
                .collect::<Vec<_>>(),
        )
    };
    shape(last) != shape(next) || since_last >= RTT_REFRESH
}

/// Short text for a route, as the participants list shows it.
pub fn route_text(route: Route, rtt_ms: Option<u32>) -> String {
    let name = match route {
        Route::Direct => "direto",
        Route::Relay => "relay",
        Route::Unknown => "conectando",
    };
    match rtt_ms {
        Some(ms) if ms >= 1_000 => format!("{name} · {:.1} s", ms as f64 / 1000.0),
        Some(ms) => format!("{name} · {ms} ms"),
        None => name.to_owned(),
    }
}

/// One friend's verdict, for the participants list and the log.
pub fn verdict_text(verdict: &Verdict) -> String {
    if !verdict.udp {
        return "UDP bloqueado".to_owned();
    }
    format!(
        "IPv6 {} · NAT {}",
        ipv6_label(verdict.ipv6),
        nat_label(verdict.nat)
    )
}

/// The room's route map as one log line: each member's verdict and every
/// route a member reported, a pair listed once when both sides agree.
/// `with_rtt: false` gives the map's shape, to log only when it changes.
/// `None` while nobody has reported anything.
pub fn route_map(members: &[Member], with_rtt: bool) -> Option<String> {
    let nicks: HashMap<EndpointId, &str> = members
        .iter()
        .filter_map(|member| Some((member.network.as_ref()?.media?, member.nick.as_str())))
        .collect();
    let mut parts = Vec::new();
    for member in members {
        if let Some(verdict) = member.network.as_ref().and_then(|report| report.verdict) {
            parts.push(format!("{}: {}", member.nick, verdict_text(&verdict)));
        }
    }
    let mut listed: Vec<(EndpointId, EndpointId, Route)> = Vec::new();
    for member in members {
        let Some(report) = &member.network else {
            continue;
        };
        let Some(from) = report.media else { continue };
        for path in &report.paths {
            let Some(to) = nicks.get(&path.to) else {
                continue;
            };
            if listed.contains(&(path.to, from, path.route)) {
                continue;
            }
            listed.push((from, path.to, path.route));
            let route = if with_rtt {
                route_text(path.route, path.rtt_ms)
            } else {
                route_text(path.route, None)
            };
            parts.push(format!("{}→{to} {route}", member.nick));
        }
    }
    (!parts.is_empty()).then(|| format!("Mapa de rotas · {}", parts.join(" · ")))
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;
    use uuid::Uuid;

    use super::*;

    fn member(nick: &str, report: Option<NetworkReport>) -> Member {
        Member {
            id: Uuid::new_v4(),
            nick: nick.into(),
            owner: false,
            profile: Default::default(),
            streams: Vec::new(),
            file_contact: None,
            network: report,
        }
    }

    fn path(to: EndpointId, route: Route, rtt_ms: u32) -> PathReport {
        PathReport {
            to,
            route,
            rtt_ms: Some(rtt_ms),
        }
    }

    #[test]
    fn rtts_keep_two_significant_digits() {
        assert_eq!(round_rtt(12.4), 12);
        assert_eq!(round_rtt(147.0), 150);
        assert_eq!(round_rtt(3_123.0), 3_100);
        assert_eq!(round_rtt(999.0), 1_000);
    }

    #[test]
    fn a_route_change_goes_out_at_once_and_rtts_only_every_30_s() {
        let friend = SecretKey::generate().public();
        let relay = NetworkReport {
            paths: vec![path(friend, Route::Relay, 3_100)],
            ..Default::default()
        };
        let slower = NetworkReport {
            paths: vec![path(friend, Route::Relay, 4_200)],
            ..Default::default()
        };
        let direct = NetworkReport {
            paths: vec![path(friend, Route::Direct, 12)],
            ..Default::default()
        };
        let second = Duration::from_secs(1);
        assert!(worth_publishing(None, &relay, Duration::ZERO));
        assert!(!worth_publishing(Some(&relay), &relay, 60 * second));
        assert!(!worth_publishing(Some(&relay), &slower, 29 * second));
        assert!(worth_publishing(Some(&relay), &slower, 30 * second));
        assert!(worth_publishing(Some(&relay), &direct, second));
    }

    #[test]
    fn reports_from_newer_versions_still_read() -> serde_json::Result<()> {
        let friend = SecretKey::generate().public();
        let json = serde_json::json!({
            "verdict": { "udp": true, "ipv6": "carrier_grade", "nat": "symmetric" },
            "paths": [{ "to": friend, "route": "via_friend", "rtt_ms": 40 }],
            "goodput_kbps": 5_000,
        });
        let report: NetworkReport = serde_json::from_value(json)?;
        let verdict = report.verdict.unwrap();
        assert_eq!(verdict.ipv6, Ipv6Access::None);
        assert_eq!(verdict.nat, NatKind::Unknown);
        assert_eq!(report.paths[0].route, Route::Unknown);
        Ok(())
    }

    #[test]
    fn members_from_older_versions_have_no_report() -> serde_json::Result<()> {
        let old = serde_json::json!({
            "id": Uuid::new_v4(),
            "nick": "Caio",
            "streams": [],
        });
        let member: Member = serde_json::from_value(old)?;
        assert!(member.network.is_none());
        assert!(!serde_json::to_string(&member)?.contains("network"));
        Ok(())
    }

    #[test]
    fn the_route_map_lists_each_agreeing_pair_once() {
        let (bia, caio, gabi) = (
            SecretKey::generate().public(),
            SecretKey::generate().public(),
            SecretKey::generate().public(),
        );
        let members = [
            member(
                "Bia",
                Some(NetworkReport {
                    media: Some(bia),
                    verdict: Some(Verdict {
                        udp: true,
                        ipv6: Ipv6Access::Native,
                        nat: NatKind::Easy,
                    }),
                    paths: vec![path(caio, Route::Direct, 12)],
                }),
            ),
            member(
                "Caio",
                Some(NetworkReport {
                    media: Some(caio),
                    verdict: Some(Verdict {
                        udp: true,
                        ipv6: Ipv6Access::None,
                        nat: NatKind::Hard,
                    }),
                    paths: vec![
                        path(bia, Route::Direct, 14),
                        path(gabi, Route::Relay, 3_100),
                    ],
                }),
            ),
            member(
                "Gabi",
                Some(NetworkReport {
                    media: Some(gabi),
                    ..Default::default()
                }),
            ),
            member("Antigo", None),
        ];
        assert_eq!(
            route_map(&members, true).as_deref(),
            Some(
                "Mapa de rotas · Bia: IPv6 nativo · NAT comum · \
                 Caio: IPv6 nenhum · NAT porta muda por destino · \
                 Bia→Caio direto · 12 ms · Caio→Gabi relay · 3.1 s"
            )
        );
        assert_eq!(
            route_map(&members, false).as_deref(),
            Some(
                "Mapa de rotas · Bia: IPv6 nativo · NAT comum · \
                 Caio: IPv6 nenhum · NAT porta muda por destino · \
                 Bia→Caio direto · Caio→Gabi relay"
            )
        );
        assert_eq!(route_map(&members[3..], true), None);
    }

    #[test]
    fn the_probe_becomes_facts_with_the_media_port() {
        let mut report = NetReport::default();
        report.udp_v4 = true;
        report.mapping_varies_by_dest_ipv4 = Some(true);
        report.global_v4 = Some("203.0.113.7:40123".parse().unwrap());
        let facts = gather(&report, Some(51_000));
        assert!(facts.udp_v4 && !facts.udp_v6);
        assert_eq!(facts.nat(), NatKind::Hard);
        assert_eq!(facts.port_v4, Some(51_000));
    }

    /// Probes this machine's real network through iroh's relays:
    /// `cargo test --locked live_network_check -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "needs the Internet"]
    async fn live_network_check() {
        let log = Diagnostics::default();
        let media = MediaEndpoint::shared(false, &log).await.unwrap();
        let mut reports = media.net_report();
        let report =
            tokio::time::timeout(std::time::Duration::from_secs(20), reports.initialized())
                .await
                .expect("no network report in 20 s");
        let facts = gather(&report, media.ports().ipv4);
        println!("{}", describe(&facts));
        for tip in advice(&facts) {
            println!("- {}", advice_text(tip));
        }
    }

    #[test]
    fn the_log_line_names_the_advice_and_no_address() {
        let facts = NetFacts {
            udp_v4: true,
            udp_v6: false,
            mapping_varies_v4: Some(true),
            local_v6: vec![Ipv6Addr::new(
                0x2001, 0, 0x4136, 0xe378, 0x8000, 0x63bf, 0x3fff, 0xfdd2,
            )],
            port_v4: Some(51_000),
        };
        let line = describe(&facts);
        assert!(line.contains("IPv6=só túnel"), "{line}");
        assert!(line.contains("encaminhar porta UDP 51000"), "{line}");
        assert!(!line.contains("2001:0:4136"), "{line}");
    }
}
