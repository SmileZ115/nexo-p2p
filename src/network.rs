//! Checks what this machine's network means for direct connections to
//! friends (IPv6, how the router maps ports, whether UDP gets out) and keeps
//! the answer for the settings screen. The decisions live in
//! `janjinha_core::network`; this module gathers the facts from iroh's probe
//! of the media endpoint and from the network interfaces.

use std::{net::Ipv6Addr, sync::Mutex};

use iroh::{Watcher as _, unstable_net_report::NetReport};
use janjinha_core::network::{Advice, Ipv6Access, NatKind, NetFacts, advice};

use crate::{diagnostics::Diagnostics, moq::MediaEndpoint};

static FACTS: Mutex<Option<NetFacts>> = Mutex::new(None);

/// The latest facts, `None` until the first probe finishes.
pub fn facts() -> Option<NetFacts> {
    FACTS.lock().unwrap().clone()
}

/// Opens the Internet media endpoint and follows its network probe for as
/// long as the app runs, logging whenever the verdict changes.
pub async fn watch(log: Diagnostics) {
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

#[cfg(test)]
mod tests {
    use super::*;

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
