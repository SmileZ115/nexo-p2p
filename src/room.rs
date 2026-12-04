use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt;
use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr, Watcher,
    address_lookup::{DnsAddressLookup, PkarrPublisher, PkarrResolver},
    endpoint::{
        BindOpts, Connection, Incoming, PortmapperConfig, QuicTransportConfig, RecvStream,
        SendStream,
        TransportAddrUsage, presets,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use subtle::ConstantTimeEq;
use tokio::{
    runtime::Handle,
    sync::mpsc,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use uuid::Uuid;

use crate::{
    diagnostics::Diagnostics,
    network::NetworkReport,
    profile::{ProfileImages, RoomProfile},
    signal,
};

const LINK_PREFIX: &str = "janjinha://sala/2/";
const LEGACY_LINK_PREFIX: &str = "janjinha://sala/1/";
const ALPN: &[u8] = b"janjinha/sala/1";
const MAX_LINK: usize = 8192;
const MAX_FRAME: usize = 192 * 1024;
const MAX_MEMBERS: usize = 24;
pub const MAX_STREAMS_PER_MEMBER: usize = 24;
const QUEUE: usize = 256;
const JOIN_TIMEOUT: Duration = Duration::from_secs(25);

pub fn is_invite(input: &str) -> bool {
    input.starts_with(LINK_PREFIX) || input.starts_with(LEGACY_LINK_PREFIX)
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LiveStream {
    pub id: Uuid,
    #[serde(default)]
    pub revision: u64,
    pub title: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Member {
    pub id: Uuid,
    pub nick: String,
    #[serde(default)]
    pub owner: bool,
    #[serde(default, skip_serializing_if = "RoomProfile::is_default")]
    pub profile: RoomProfile,
    pub streams: Vec<LiveStream>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_contact: Option<FileContact>,
    /// The member's network verdict and media routes; older versions
    /// neither send nor read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkReport>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FileContact {
    pub address: EndpointAddr,
    signature: iroh::Signature,
}

impl FileContact {
    fn signed_bytes(access: Uuid, member: Uuid, address: &EndpointAddr) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&(
            "janjinha/room-files/1",
            access,
            member,
            address,
        ))?)
    }

    fn verify(&self, access: Uuid, member: Uuid) -> bool {
        self.address.addrs.len() <= 32
            && Self::signed_bytes(access, member, &self.address)
                .is_ok_and(|message| self.address.id.verify(&message, &self.signature).is_ok())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StreamKey {
    pub owner: Uuid,
    pub stream: Uuid,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PeerMessage {
    Watch {
        stream: Uuid,
        request: Uuid,
    },
    Offer {
        stream: Uuid,
        request: Uuid,
        code: String,
    },
    Answer {
        stream: Uuid,
        request: Uuid,
        code: String,
    },
    Unwatch {
        stream: Uuid,
        request: Uuid,
    },
    Failed {
        stream: Uuid,
        request: Uuid,
        message: String,
    },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RoomEvent {
    Welcome {
        id: Uuid,
        title: String,
    },
    State {
        members: Vec<Member>,
    },
    ProfileImages {
        member: Uuid,
        version: Uuid,
        images: ProfileImages,
    },
    Peer {
        from: Uuid,
        message: PeerMessage,
    },
    Denied {
        message: String,
    },
    #[serde(other)]
    Ignored,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Publish {
        streams: Vec<LiveStream>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nick: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile: Option<RoomProfile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        images: Option<ProfileImages>,
    },
    Route {
        to: Uuid,
        message: PeerMessage,
    },
    ViewProfile {
        member: Uuid,
    },
    FileContact {
        contact: FileContact,
    },
    Network {
        report: NetworkReport,
    },
    #[serde(other)]
    Ignored,
}

#[derive(Deserialize, Serialize)]
struct Join {
    access: Uuid,
    nick: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct Invite {
    host: EndpointAddr,
    access: Uuid,
    lan: bool,
}

impl Invite {
    fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        ensure!(input.len() <= MAX_LINK, "O convite é grande demais.");
        let input = input
            .strip_prefix('<')
            .and_then(|value| value.strip_suffix('>'))
            .unwrap_or(input);
        let input = input.replace("\\_", "_").replace("\\-", "-");
        let legacy = input.starts_with(LEGACY_LINK_PREFIX);
        let encoded = input
            .strip_prefix(if legacy {
                LEGACY_LINK_PREFIX
            } else {
                LINK_PREFIX
            })
            .context("Cole um link de sala do Janjinha.")?;
        let data = URL_SAFE_NO_PAD
            .decode(encoded)
            .context("O link da sala está incompleto.")?;
        let invite: Self = if legacy {
            serde_json::from_slice(&data).context("Link de sala inválido.")?
        } else {
            let (invite, trailing) =
                postcard::take_from_bytes(&data).map_err(|_| anyhow!("Link de sala inválido."))?;
            ensure!(trailing.is_empty(), "Link de sala inválido.");
            invite
        };
        ensure!(
            !invite.access.is_nil() && !invite.host.addrs.is_empty(),
            "Link de sala inválido."
        );
        Ok(invite)
    }

    fn link(&self) -> Result<String> {
        let bytes = postcard::to_allocvec(self).map_err(|error| anyhow!(error))?;
        Ok(format!("{LINK_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes)))
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct RecentRoom {
    pub title: String,
    invite: Invite,
    owner: Option<RoomOwner>,
}

impl RecentRoom {
    pub fn owned(&self) -> bool {
        self.owner.is_some()
    }

    pub fn same_room(&self, other: &Self) -> bool {
        self.invite.host.id == other.invite.host.id && self.invite.access == other.invite.access
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct RoomOwner {
    key: SecretKey,
    ipv4_port: Option<u16>,
    ipv6_port: Option<u16>,
}

pub struct Room {
    pub id: Uuid,
    pub title: String,
    pub creator: bool,
    announced_file_address: Option<EndpointAddr>,
    pub members: Vec<Member>,
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<RoomEvent>,
    announced: Vec<LiveStream>,
    announced_nick: String,
    announced_profile: RoomProfile,
    invite: Invite,
    endpoint: Endpoint,
    runner: JoinHandle<()>,
    runtime: Handle,
}

impl Room {
    pub async fn create(title: String, nick: String, lan: bool, log: Diagnostics) -> Result<Self> {
        let title = signal::stream_title(&title).unwrap_or_else(|| format!("Sala de {nick}"));
        let owner = RoomOwner {
            key: SecretKey::generate(),
            ipv4_port: None,
            ipv6_port: None,
        };
        Self::host(title, nick, lan, Uuid::new_v4(), owner, log).await
    }

    pub async fn reopen(
        recent: RecentRoom,
        nick: String,
        lan: bool,
        log: Diagnostics,
    ) -> Result<Self> {
        let Some(owner) = recent.owner else {
            return Self::join_invite(recent.invite, nick, lan, true, log).await;
        };
        ensure!(
            owner.key.public() == recent.invite.host.id,
            "Identidade da sala salva inválida."
        );
        Self::host(
            recent.title,
            nick,
            lan || recent.invite.lan,
            recent.invite.access,
            owner,
            log,
        )
        .await
    }

    async fn host(
        title: String,
        nick: String,
        lan: bool,
        access: Uuid,
        owner: RoomOwner,
        log: Diagnostics,
    ) -> Result<Self> {
        let endpoint = bind(lan, Some(&owner), &log).await?;
        if !lan
            && timeout(Duration::from_secs(15), endpoint.online())
                .await
                .is_err()
        {
            log_relay_status(&endpoint, &log);
            log.warn("sala", "Relay indisponível. A sala continua aberta e o convite pela Internet será liberado quando houver uma rota.");
        }
        ensure!(
            !endpoint.addr().addrs.is_empty(),
            "A interface de rede ainda está indisponível."
        );
        let invite = Invite {
            host: endpoint.addr(),
            access,
            lan,
        };
        let id = Uuid::new_v4();
        let local = Member {
            id,
            nick: nick.clone(),
            owner: true,
            profile: RoomProfile::default(),
            streams: Vec::new(),
            file_contact: None,
            network: None,
        };
        let (tx, inbox) = mpsc::channel(QUEUE);
        let (outbox, rx) = mpsc::channel(QUEUE);
        let runner = tokio::spawn(serve(
            endpoint.clone(),
            invite.access,
            title.clone(),
            local.clone(),
            inbox,
            outbox,
            log.clone(),
        ));
        log.info(
            "sala",
            format_args!("Sala aberta · {}", address_summary(&invite.host, lan)),
        );
        Ok(Self {
            id,
            title,
            creator: true,
            announced_file_address: None,
            members: vec![local],
            tx,
            rx,
            announced: Vec::new(),
            announced_nick: nick,
            announced_profile: RoomProfile::default(),
            invite,
            endpoint,
            runner,
            runtime: Handle::current(),
        })
    }

    pub async fn join(input: String, nick: String, lan: bool, log: Diagnostics) -> Result<Self> {
        Self::join_invite(Invite::parse(&input)?, nick, lan, false, log).await
    }

    async fn join_invite(
        mut invite: Invite,
        nick: String,
        lan: bool,
        recent: bool,
        log: Diagnostics,
    ) -> Result<Self> {
        let lan = lan || invite.lan;
        let endpoint = bind(lan, None, &log).await?;
        log.info(
            "sala",
            format_args!(
                "Entrando por {} · {}",
                if recent { "sala recente" } else { "convite" },
                address_summary(&invite.host, lan),
            ),
        );
        let connection = timeout(
            JOIN_TIMEOUT,
            dial(&endpoint, &mut invite.host, !lan, &log),
        )
        .await
        .map_err(|_| {
            if !lan { log_relay_status(&endpoint, &log); }
            anyhow!("Não houve resposta da sala. Confirme se o anfitrião está online e se o convite ainda é atual.")
        })??;
        let (mut send, mut recv, id, title) = timeout(Duration::from_secs(6), async {
            let (mut send, mut recv) = connection.open_bi().await?;
            write_frame(
                &mut send,
                &Join {
                    access: invite.access,
                    nick: nick.clone(),
                },
            )
            .await?;
            match read_frame(&mut recv).await? {
                RoomEvent::Welcome { id, title } => Ok((send, recv, id, title)),
                RoomEvent::Denied { message } => bail!("{message}"),
                _ => bail!("A sala respondeu com um protocolo inesperado."),
            }
        })
        .await
        .inspect_err(|_| {
            log.warn("sala", "Timeout no estágio=handshake (6s)");
        })
        .context("A conexão abriu, mas a sala demorou para confirmar a entrada.")??;
        if let Ok(Some(info)) = timeout(
            Duration::from_millis(350),
            endpoint.remote_info(invite.host.id),
        )
        .await
        {
            let active: Vec<_> = info
                .into_addrs()
                .filter(|addr| matches!(addr.usage(), TransportAddrUsage::Active))
                .map(|addr| addr.into_addr())
                .collect();
            log.info(
                "sala",
                format_args!(
                    "Entrada confirmada · rota direta={} · relay={}",
                    active.iter().any(|addr| addr.is_ip()),
                    active.iter().any(|addr| addr.is_relay()),
                ),
            );
            // Save the working path along with the latest advertised addresses.
            invite.host.addrs.extend(active);
        }
        let (tx, mut inbox) = mpsc::channel(QUEUE);
        let (outbox, rx) = mpsc::channel(QUEUE);
        let runner = tokio::spawn(async move {
            let write = async {
                while let Some(command) = inbox.recv().await {
                    write_frame(&mut send, &command).await?;
                }
                Ok::<_, anyhow::Error>(())
            };
            let read = async {
                loop {
                    let packet: RoomEvent = read_frame(&mut recv).await?;
                    if outbox.send(packet).await.is_err() {
                        return Ok(());
                    }
                }
            };
            let result = tokio::select! { result = write => result, result = read => result };
            if let Err(error) = result {
                log.warn(
                    "sala",
                    format_args!("Conexão com a sala encerrada · {error}"),
                );
            }
            connection.close(0u32.into(), b"");
        });
        Ok(Self {
            id,
            title: signal::stream_title(&title).unwrap_or_else(|| "Sala".into()),
            creator: false,
            announced_file_address: None,
            members: Vec::new(),
            tx,
            rx,
            announced: Vec::new(),
            announced_nick: nick,
            announced_profile: RoomProfile::default(),
            invite,
            endpoint,
            runner,
            runtime: Handle::current(),
        })
    }

    fn current_invite(&self) -> Invite {
        if self.creator {
            Invite {
                host: self.endpoint.addr(),
                access: self.invite.access,
                lan: self.invite.lan,
            }
        } else {
            self.invite.clone()
        }
    }

    pub fn is_lan(&self) -> bool {
        self.invite.lan
    }

    pub fn invite_link(&self) -> Result<String> {
        let invite = self.current_invite();
        let relay_online = !self.creator
            || self
                .endpoint
                .home_relay_status()
                .get()
                .iter()
                .any(|status| status.is_connected());
        ensure!(
            invite.lan
                || invite
                    .host
                    .addrs
                    .iter()
                    .any(|addr| internet_route(addr) && (!addr.is_relay() || relay_online)),
            "Nenhuma rota pela Internet está disponível. Aguarde o relay conectar e tente copiar o convite novamente."
        );
        invite.link()
    }

    pub fn bookmark(&self) -> RecentRoom {
        let owner = self.creator.then(|| {
            let sockets = self.endpoint.bound_sockets();
            RoomOwner {
                key: self.endpoint.secret_key().clone(),
                ipv4_port: sockets
                    .iter()
                    .find(|addr| addr.is_ipv4())
                    .map(|addr| addr.port()),
                ipv6_port: sockets
                    .iter()
                    .find(|addr| addr.is_ipv6())
                    .map(|addr| addr.port()),
            }
        });
        RecentRoom {
            title: self.title.clone(),
            invite: self.current_invite(),
            owner,
        }
    }

    pub async fn close(mut self) {
        self.runner.abort();
        let _ = (&mut self.runner).await;
        self.endpoint.close().await;
    }

    pub fn publish(
        &mut self,
        streams: Vec<LiveStream>,
        nick: &str,
        profile: &RoomProfile,
        images: &ProfileImages,
    ) {
        let new_nick = (nick != self.announced_nick).then(|| nick.to_owned());
        let new_profile = (profile != &self.announced_profile).then(|| profile.clone());
        if (streams != self.announced || new_nick.is_some() || new_profile.is_some())
            && self
                .tx
                .try_send(Command::Publish {
                    streams: streams.clone(),
                    nick: new_nick,
                    images: (profile.images != self.announced_profile.images)
                        .then(|| images.clone()),
                    profile: new_profile,
                })
                .is_ok()
        {
            self.announced = streams;
            self.announced_nick = nick.to_owned();
            self.announced_profile.clone_from(profile);
        }
    }

    fn creator_message(&self, member: Uuid) -> Vec<u8> {
        let mut message = b"Janjinha / Criador / 1".to_vec();
        message.extend_from_slice(self.invite.host.id.as_bytes());
        message.extend_from_slice(self.invite.access.as_bytes());
        message.extend_from_slice(member.as_bytes());
        message
    }

    pub fn creator_proof(&self, code: &str) -> Option<iroh::Signature> {
        Some(crate::profile::creator_secret(code)?.sign(&self.creator_message(self.id)))
    }

    pub fn is_project_creator(&self, member: &Member) -> bool {
        member.profile.creator_proof.as_ref().is_some_and(|proof| {
            crate::profile::verify_creator(&self.creator_message(member.id), proof)
        })
    }

    pub fn recognition(
        &self,
        identity: &iroh::SecretKey,
        grants: crate::profile::recognition::Grants,
    ) -> Option<crate::profile::recognition::Recognition> {
        crate::profile::recognition::Recognition::for_room(
            identity,
            grants,
            self.invite.host.id,
            self.invite.access,
            self.id,
        )
    }

    pub fn recognized_badges(&self, member: &Member) -> [bool; 2] {
        member
            .profile
            .recognition
            .as_ref()
            .map_or([false; 2], |proof| {
                proof.verify(self.invite.host.id, self.invite.access, member.id)
            })
    }

    /// Tells the room this app's network report; `false` if the room's queue
    /// is full, to retry later.
    pub fn publish_network(&self, report: NetworkReport) -> bool {
        self.tx.try_send(Command::Network { report }).is_ok()
    }

    pub fn request_profile(&self, member: Uuid) -> bool {
        self.tx.try_send(Command::ViewProfile { member }).is_ok()
    }

    pub fn route(&self, to: Uuid, message: PeerMessage) -> Result<()> {
        self.tx
            .try_send(Command::Route { to, message })
            .map_err(|_| anyhow::anyhow!("A conexão com a sala está indisponível."))
    }

    pub fn file_scope(&self) -> Uuid {
        self.invite.access
    }

    pub fn publish_file_contact(&mut self, endpoint: &Endpoint) {
        let address = endpoint.addr();
        if self.announced_file_address.as_ref() == Some(&address) {
            return;
        }
        let Ok(message) = FileContact::signed_bytes(self.file_scope(), self.id, &address) else {
            return;
        };
        let contact = FileContact {
            address: address.clone(),
            signature: endpoint.secret_key().sign(&message),
        };
        if self.tx.try_send(Command::FileContact { contact }).is_ok() {
            self.announced_file_address = Some(address);
        }
    }

    pub fn validate_file_contacts(&self, members: &mut [Member]) {
        for member in members {
            if member
                .file_contact
                .as_ref()
                .is_some_and(|contact| !contact.verify(self.file_scope(), member.id))
            {
                member.file_contact = None;
            }
        }
    }

    pub fn event(&mut self) -> Option<RoomEvent> {
        self.rx.try_recv().ok()
    }

    pub fn disconnected(&self) -> bool {
        self.rx.is_closed()
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        self.runner.abort();
        if !self.endpoint.is_closed() {
            let endpoint = self.endpoint.clone();
            self.runtime.spawn(async move { endpoint.close().await });
        }
    }
}

fn address_summary(addr: &EndpointAddr, lan: bool) -> String {
    let ips = addr.addrs.iter().filter(|addr| addr.is_ip()).count();
    let relays = addr.addrs.iter().filter(|addr| addr.is_relay()).count();
    let mode = if lan { "LAN" } else { "Internet" };
    format!(
        "id={} · modo={mode} · endereços diretos={ips} · relays={relays}",
        addr.id.fmt_short()
    )
}

fn internet_route(address: &TransportAddr) -> bool {
    match address {
        TransportAddr::Relay(_) => true,
        TransportAddr::Ip(address) => match address.ip() {
            IpAddr::V4(ip) => {
                let [first, second, _, _] = ip.octets();
                !(ip.is_private()
                    || ip.is_loopback()
                    || ip.is_link_local()
                    || ip.is_broadcast()
                    || ip.is_documentation()
                    || ip.is_multicast()
                    || first == 0
                    || first >= 240
                    || (first == 100 && (64..=127).contains(&second)))
            }
            IpAddr::V6(ip) => {
                (ip.segments()[0] & 0xe000) == 0x2000
                    && !(ip.segments()[0] == 0x2001 && ip.segments()[1] == 0x0db8)
            }
        },
        _ => false,
    }
}

fn log_relay_status(endpoint: &Endpoint, log: &Diagnostics) {
    let status = endpoint.home_relay_status().get();
    let connected = status.iter().filter(|item| item.is_connected()).count();
    let failures = status
        .iter()
        .filter(|item| item.last_error().is_some())
        .count();
    log.warn("sala", format_args!(
        "Estado da rota pela Internet · relays escolhidos={} · conectados={connected} · com falha recente={failures}",
        status.len(),
    ));
    for item in &status {
        if let Some(error) = item.last_error() {
            log.warn("sala", format_args!("Erro no relay · {error}"));
        }
    }
    let diag_log = log.clone();
    std::thread::spawn(move || probe_relay_connectivity(&diag_log));
}

fn probe_relay_connectivity(log: &Diagnostics) {
    use std::net::ToSocketAddrs;
    let host = "use1-1.relay.n0.iroh.link";
    match (host, 443).to_socket_addrs() {
        Ok(addrs) => {
            let ips: Vec<String> = addrs.take(4).map(|a| a.ip().to_string()).collect();
            log.info(
                "sala",
                format_args!("Sondagem DNS do relay ({host}) · IPs={}", ips.join(", ")),
            );
        }
        Err(error) => {
            log.warn(
                "sala",
                format_args!("Sondagem DNS do relay ({host}) falhou · {error}"),
            );
        }
    }
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
        .into();
    match agent
        .get(&format!("https://{host}/ping"))
        .header("User-Agent", concat!("Janjinha/", env!("CARGO_PKG_VERSION")))
        .call()
    {
        Ok(response) => log.info(
            "sala",
            format_args!(
                "Sondagem HTTPS do relay ({host}) · HTTP {}",
                response.status().as_u16()
            ),
        ),
        Err(error) => log.warn(
            "sala",
            format_args!("Sondagem HTTPS do relay ({host}) falhou · {error}"),
        ),
    }
}

#[derive(Debug)]
struct HybridDnsResolver {
    fallback: iroh::dns::DnsResolver,
}

impl HybridDnsResolver {
    fn new() -> Self {
        let fallback = iroh::dns::DnsResolver::builder()
            .with_system_defaults()
            .with_fallback_mode(iroh::dns::FallbackMode::Eager)
            .build();
        Self { fallback }
    }
}

impl iroh::dns::Resolver for HybridDnsResolver {
    fn lookup_ipv4(
        &self,
        host: String,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = std::result::Result<
                        iroh::dns::BoxIter<Ipv4Addr>,
                        iroh::dns::DnsError,
                    >,
                > + Send
                + 'static,
        >,
    > {
        let fallback = self.fallback.clone();
        Box::pin(async move {
            let trimmed = host.trim_end_matches('.').to_owned();
            let system = tokio::net::lookup_host((trimmed.as_str(), 443));
            let hickory = fallback.lookup_ipv4(host.clone(), Duration::from_secs(4));
            tokio::pin!(system);
            tokio::pin!(hickory);
            tokio::select! {
                res = &mut system => {
                    if let Ok(addrs) = res {
                        let ips: Vec<Ipv4Addr> = addrs
                            .filter_map(|addr| match addr.ip() {
                                IpAddr::V4(ip) => Some(ip),
                                IpAddr::V6(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let iter: iroh::dns::BoxIter<Ipv4Addr> = Box::new(ips.into_iter());
                            return Ok(iter);
                        }
                    }
                    let ips: Vec<Ipv4Addr> = hickory
                        .await?
                        .filter_map(|ip| match ip {
                            IpAddr::V4(v4) => Some(v4),
                            IpAddr::V6(_) => None,
                        })
                        .collect();
                    let boxed: iroh::dns::BoxIter<Ipv4Addr> = Box::new(ips.into_iter());
                    Ok(boxed)
                }
                res = &mut hickory => {
                    if let Ok(iter) = res {
                        let ips: Vec<Ipv4Addr> = iter
                            .filter_map(|ip| match ip {
                                IpAddr::V4(v4) => Some(v4),
                                IpAddr::V6(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let boxed: iroh::dns::BoxIter<Ipv4Addr> = Box::new(ips.into_iter());
                            return Ok(boxed);
                        }
                    }
                    if let Ok(addrs) = system.await {
                        let ips: Vec<Ipv4Addr> = addrs
                            .filter_map(|addr| match addr.ip() {
                                IpAddr::V4(ip) => Some(ip),
                                IpAddr::V6(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let iter: iroh::dns::BoxIter<Ipv4Addr> = Box::new(ips.into_iter());
                            return Ok(iter);
                        }
                    }
                    let ips: Vec<Ipv4Addr> = fallback
                        .lookup_ipv4(host, Duration::from_secs(3))
                        .await?
                        .filter_map(|ip| match ip {
                            IpAddr::V4(v4) => Some(v4),
                            IpAddr::V6(_) => None,
                        })
                        .collect();
                    let boxed: iroh::dns::BoxIter<Ipv4Addr> = Box::new(ips.into_iter());
                    Ok(boxed)
                }
            }
        })
    }

    fn lookup_ipv6(
        &self,
        host: String,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = std::result::Result<
                        iroh::dns::BoxIter<Ipv6Addr>,
                        iroh::dns::DnsError,
                    >,
                > + Send
                + 'static,
        >,
    > {
        let fallback = self.fallback.clone();
        Box::pin(async move {
            let trimmed = host.trim_end_matches('.').to_owned();
            let system = tokio::net::lookup_host((trimmed.as_str(), 443));
            let hickory = fallback.lookup_ipv6(host.clone(), Duration::from_secs(4));
            tokio::pin!(system);
            tokio::pin!(hickory);
            tokio::select! {
                res = &mut system => {
                    if let Ok(addrs) = res {
                        let ips: Vec<Ipv6Addr> = addrs
                            .filter_map(|addr| match addr.ip() {
                                IpAddr::V6(ip) => Some(ip),
                                IpAddr::V4(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let iter: iroh::dns::BoxIter<Ipv6Addr> = Box::new(ips.into_iter());
                            return Ok(iter);
                        }
                    }
                    let ips: Vec<Ipv6Addr> = hickory
                        .await?
                        .filter_map(|ip| match ip {
                            IpAddr::V6(v6) => Some(v6),
                            IpAddr::V4(_) => None,
                        })
                        .collect();
                    let boxed: iroh::dns::BoxIter<Ipv6Addr> = Box::new(ips.into_iter());
                    Ok(boxed)
                }
                res = &mut hickory => {
                    if let Ok(iter) = res {
                        let ips: Vec<Ipv6Addr> = iter
                            .filter_map(|ip| match ip {
                                IpAddr::V6(v6) => Some(v6),
                                IpAddr::V4(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let boxed: iroh::dns::BoxIter<Ipv6Addr> = Box::new(ips.into_iter());
                            return Ok(boxed);
                        }
                    }
                    if let Ok(addrs) = system.await {
                        let ips: Vec<Ipv6Addr> = addrs
                            .filter_map(|addr| match addr.ip() {
                                IpAddr::V6(ip) => Some(ip),
                                IpAddr::V4(_) => None,
                            })
                            .collect();
                        if !ips.is_empty() {
                            let iter: iroh::dns::BoxIter<Ipv6Addr> = Box::new(ips.into_iter());
                            return Ok(iter);
                        }
                    }
                    let ips: Vec<Ipv6Addr> = fallback
                        .lookup_ipv6(host, Duration::from_secs(3))
                        .await?
                        .filter_map(|ip| match ip {
                            IpAddr::V6(v6) => Some(v6),
                            IpAddr::V4(_) => None,
                        })
                        .collect();
                    let boxed: iroh::dns::BoxIter<Ipv6Addr> = Box::new(ips.into_iter());
                    Ok(boxed)
                }
            }
        })
    }

    fn lookup_txt(
        &self,
        host: String,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = std::result::Result<
                        iroh::dns::BoxIter<iroh::dns::TxtRecordData>,
                        iroh::dns::DnsError,
                    >,
                > + Send
                + 'static,
        >,
    > {
        let fallback = self.fallback.clone();
        Box::pin(async move {
            let iter = fallback.lookup_txt(host, Duration::from_secs(4)).await?;
            let records: Vec<iroh::dns::TxtRecordData> = iter.collect();
            let boxed: iroh::dns::BoxIter<iroh::dns::TxtRecordData> = Box::new(records.into_iter());
            Ok(boxed)
        })
    }

    fn clear_cache(&self) {
        self.fallback.clear_cache();
    }

    fn reset(&self) -> Box<dyn iroh::dns::Resolver> {
        Box::new(Self::new())
    }
}

pub(crate) fn hybrid_dns_resolver() -> iroh::dns::DnsResolver {
    iroh::dns::DnsResolver::custom(HybridDnsResolver::new())
}

/// Extra relays, comma-separated, from `JANJINHA_RELAYS` when the app was
/// built (baked into a release for every friend) and when it runs.
const RELAYS_VAR: &str = "JANJINHA_RELAYS";

/// The relays for Internet mode: n0's public ones plus the extra ones, such
/// as a self-hosted iroh-relay in São Paulo (n0's are in the US, Europe and
/// Asia). Each app makes the relay with the lowest latency its home relay,
/// and friends send to each other through their home relays, so a nearby
/// relay helps most when everyone has it.
pub(crate) fn internet_relays() -> RelayMode {
    let extra = extra_relays();
    if extra.is_empty() {
        return RelayMode::Default;
    }
    let map = iroh::defaults::prod::default_relay_map();
    for url in extra {
        let config = iroh::RelayConfig::new(url.clone(), None);
        map.insert(url, std::sync::Arc::new(config));
    }
    RelayMode::Custom(map)
}

/// The valid extra relays; invalid entries are left out (see
/// [`invalid_extra_relays`]).
pub(crate) fn extra_relays() -> Vec<iroh::RelayUrl> {
    configured_relays().0
}

/// Extra relay entries that are not https URLs, to warn about.
pub(crate) fn invalid_extra_relays() -> Vec<String> {
    configured_relays().1
}

fn configured_relays() -> (Vec<iroh::RelayUrl>, Vec<String>) {
    let runtime = std::env::var(RELAYS_VAR).ok();
    parse_relays(option_env!("JANJINHA_RELAYS"), runtime.as_deref())
}

fn parse_relays(
    built_in: Option<&str>,
    runtime: Option<&str>,
) -> (Vec<iroh::RelayUrl>, Vec<String>) {
    let mut valid: Vec<iroh::RelayUrl> = Vec::new();
    let mut invalid = Vec::new();
    for entry in [built_in, runtime]
        .into_iter()
        .flatten()
        .flat_map(|list| list.split([',', ';', ' ', '\n']))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        match entry.parse::<iroh::RelayUrl>() {
            Ok(url) if entry.starts_with("https://") => {
                if !valid.contains(&url) {
                    valid.push(url);
                }
            }
            _ => invalid.push(entry.to_owned()),
        }
    }
    (valid, invalid)
}

async fn dial(
    endpoint: &Endpoint,
    address: &mut EndpointAddr,
    refresh: bool,
    log: &Diagnostics,
) -> Result<Connection> {
    if refresh {
        let first = timeout(
            Duration::from_secs(3),
            endpoint.connect(address.clone(), ALPN),
        )
        .await;
        if let Ok(Ok(connection)) = first {
            return Ok(connection);
        }
        log.info(
            "sala",
            "Consultando a localização atual do criador da sala.",
        );
        let lookup = async {
            let services = endpoint.address_lookup().ok()?;
            let mut results = std::pin::pin!(services.resolve(address.id));
            while let Some(result) = results.next().await {
                if let Ok(Ok(item)) = result {
                    let found = item.into_endpoint_addr();
                    if !found.addrs.is_empty() {
                        return Some(found);
                    }
                }
            }
            None
        };
        if let Ok(Some(found)) = timeout(Duration::from_secs(4), lookup).await {
            address.addrs.extend(found.addrs);
            log.info(
                "sala",
                format_args!("Rota atualizada (estágio=pkarr-lookup) · {}", address_summary(address, false)),
            );
        } else {
            log.info(
                "sala",
                "Localização atual indisponível (estágio=pkarr-lookup) · tentando os endereços salvos.",
            );
        }
    }
    let (connect_wait, stage) = if refresh {
        (Duration::from_secs(15), "relay-connect")
    } else {
        (Duration::from_secs(5), "lan-dial")
    };
    timeout(connect_wait, endpoint.connect(address.clone(), ALPN))
        .await
        .inspect_err(|_| {
            log.warn(
                "sala",
                format_args!("Timeout no estágio={stage} ({}s)", connect_wait.as_secs()),
            );
        })
        .context("Tempo esgotado ao conectar à sala.")?
        .context("Não foi possível localizar a sala. Confira se o criador está online.")
}

async fn bind(lan: bool, owner: Option<&RoomOwner>, log: &Diagnostics) -> Result<Endpoint> {
    let make_builder = || {
        let transport = QuicTransportConfig::builder()
            .keep_alive_interval(Duration::from_secs(10))
            .build();
        let mut builder = Endpoint::builder(presets::Minimal)
            .transport_config(transport)
            .relay_mode(if lan {
                RelayMode::Disabled
            } else {
                internet_relays()
            });
        if lan {
            // A LAN-only room has no use for a router port open to the Internet.
            builder = builder.portmapper_config(PortmapperConfig::Disabled);
        } else {
            builder = builder
                .dns_resolver(hybrid_dns_resolver())
                .proxy_from_env()
                .address_lookup(DnsAddressLookup::n0_dns())
                .address_lookup(PkarrResolver::n0_dns());
        }
        if let Some(owner) = owner {
            builder = builder
                .alpns(vec![ALPN.to_vec()])
                .secret_key(owner.key.clone());
            if !lan {
                builder = builder.address_lookup(PkarrPublisher::n0_dns());
            }
        }
        builder
    };
    if let Some(owner) =
        owner.filter(|owner| owner.ipv4_port.is_some() || owner.ipv6_port.is_some())
    {
        for attempt in 1..=2 {
            let result = make_builder()
                .clear_ip_transports()
                .bind_addr((Ipv4Addr::UNSPECIFIED, owner.ipv4_port.unwrap_or(0)))?
                .bind_addr_with_opts(
                    (Ipv6Addr::UNSPECIFIED, owner.ipv6_port.unwrap_or(0)),
                    BindOpts::default().set_is_required(false),
                )?
                .bind()
                .await;
            match result {
                Ok(endpoint) => {
                    log.info("sala", "Sala reaberta com as portas salvas.");
                    return Ok(endpoint);
                }
                Err(error) => log.warn(
                    "sala",
                    format_args!("Portas salvas indisponíveis · tentativa {attempt} · {error}"),
                ),
            }
            if attempt == 1 {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        }
        log.info(
            "sala",
            "Reabrindo em outra porta com a mesma identidade de sala.",
        );
    }
    make_builder()
        .bind()
        .await
        .context("Não foi possível abrir a conexão da sala.")
}

struct Participant {
    member: Member,
    images: ProfileImages,
    outbox: mpsc::Sender<RoomEvent>,
}

enum Remote {
    Join {
        id: Uuid,
        nick: String,
        outbox: mpsc::Sender<RoomEvent>,
    },
    Command {
        id: Uuid,
        command: Command,
    },
}

async fn serve(
    endpoint: Endpoint,
    access: Uuid,
    title: String,
    local: Member,
    mut inbox: mpsc::Receiver<Command>,
    outbox: mpsc::Sender<RoomEvent>,
    log: Diagnostics,
) {
    let local_id = local.id;
    let mut people = BTreeMap::from([(
        local_id,
        Participant {
            member: local,
            images: ProfileImages::default(),
            outbox,
        },
    )]);
    let (events, mut remote) = mpsc::channel(QUEUE);
    let mut peers = JoinSet::new();
    loop {
        let changed = tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break; };
                if peers.len() >= MAX_MEMBERS - 1 {
                    incoming.refuse();
                } else {
                    let events = events.clone();
                    peers.spawn(async move {
                        let id = Uuid::new_v4();
                        let _ = serve_peer(incoming, id, access, events).await;
                        id
                    });
                }
                false
            }
            result = peers.join_next(), if !peers.is_empty() => {
                if let Some(Ok(id)) = result {
                    let removed = people.remove(&id).is_some();
                    if removed { log.info("sala", "Um participante saiu."); }
                    removed
                } else { false }
            }
            event = remote.recv() => {
                match event {
                    Some(Remote::Join { id, nick, outbox }) => {
                        if outbox.try_send(RoomEvent::Welcome { id, title: title.clone() }).is_ok() {
                            people.insert(id, Participant { images: ProfileImages::default(), member: Member { id, nick, owner: false, profile: RoomProfile::default(), streams: Vec::new(), file_contact: None, network: None }, outbox });
                            log.info("sala", "Um participante entrou.");
                            true
                        } else { false }
                    }
                    Some(Remote::Command { id, command }) => apply(&mut people, id, access, command),
                    None => break,
                }
            }
            command = inbox.recv() => {
                let Some(command) = command else { break; };
                apply(&mut people, local_id, access, command)
            }
        };
        if changed {
            while !publish_members(&mut people) {}
            if !people.contains_key(&local_id) {
                break;
            }
        }
    }
}

fn apply(
    people: &mut BTreeMap<Uuid, Participant>,
    sender: Uuid,
    access: Uuid,
    command: Command,
) -> bool {
    if !people.contains_key(&sender) {
        return false;
    }
    match command {
        Command::Ignored => false,
        Command::FileContact { contact } => {
            let Some(peer) = people.get_mut(&sender) else {
                return false;
            };
            if !contact.verify(access, sender)
                || peer.member.file_contact.as_ref() == Some(&contact)
            {
                return false;
            }
            peer.member.file_contact = Some(contact);
            true
        }
        Command::Network { mut report } => {
            report.paths.truncate(MAX_MEMBERS);
            let Some(peer) = people.get_mut(&sender) else {
                return false;
            };
            if peer.member.network.as_ref() == Some(&report) {
                return false;
            }
            peer.member.network = Some(report);
            true
        }
        Command::ViewProfile { member } => {
            if let Some(participant) = people.get(&member)
                && let Some(version) = participant.member.profile.images
                && let Some(viewer) = people.get(&sender)
            {
                let _ = viewer.outbox.try_send(RoomEvent::ProfileImages {
                    member,
                    version,
                    images: participant.images.clone(),
                });
            }
            false
        }
        Command::Publish {
            mut streams,
            nick,
            profile,
            images,
        } => {
            streams.truncate(MAX_STREAMS_PER_MEMBER);
            for stream in &mut streams {
                stream.title =
                    signal::stream_title(&stream.title).unwrap_or_else(|| "Transmissão".into());
            }
            streams.sort_unstable_by_key(|stream| stream.id);
            streams.dedup_by_key(|stream| stream.id);
            let Some(participant) = people.get_mut(&sender) else {
                return false;
            };
            let member = &mut participant.member;
            let mut changed = member.streams != streams;
            if let Some(nick) = nick
                .as_deref()
                .and_then(signal::nickname)
                .filter(|nick| *nick != member.nick)
            {
                member.nick = nick;
                changed = true;
            }
            if let Some(mut profile) = profile {
                profile.normalize();
                if profile.images != member.profile.images {
                    let mut images = images.unwrap_or_default();
                    images.normalize();
                    if images.empty() {
                        profile.images = None;
                    }
                    participant.images = images;
                }
                if profile != member.profile {
                    member.profile = profile;
                    changed = true;
                }
            }
            member.streams = streams;
            changed
        }
        Command::Route { to, message } if sender != to => {
            let Some(destination) = people.get(&to) else {
                return false;
            };
            if matches!(
                destination.outbox.try_send(RoomEvent::Peer {
                    from: sender,
                    message,
                }),
                Err(mpsc::error::TrySendError::Closed(_))
            ) {
                people.remove(&to);
                return true;
            }
            false
        }
        Command::Route { .. } => false,
    }
}

fn publish_members(people: &mut BTreeMap<Uuid, Participant>) -> bool {
    let mut members: Vec<_> = people.values().map(|peer| peer.member.clone()).collect();
    // Preserve the original frame limit for clients running older versions.
    if serde_json::to_vec(&RoomEvent::State {
        members: members.clone(),
    })
    .is_ok_and(|data| data.len() > MAX_FRAME)
    {
        for member in &mut members {
            member.profile = RoomProfile::default();
        }
    }
    people.retain(|_, peer| {
        !matches!(
            peer.outbox.try_send(RoomEvent::State {
                members: members.clone(),
            }),
            Err(mpsc::error::TrySendError::Closed(_))
        )
    });
    people.len() == members.len()
}

async fn serve_peer(
    incoming: Incoming,
    id: Uuid,
    access: Uuid,
    events: mpsc::Sender<Remote>,
) -> Result<()> {
    let (connection, mut send, mut recv, join) = timeout(JOIN_TIMEOUT, async {
        let connection = incoming.await?;
        let (send, mut recv) = connection.accept_bi().await?;
        let join: Join = read_frame(&mut recv).await?;
        Ok::<_, anyhow::Error>((connection, send, recv, join))
    })
    .await??;
    if !bool::from(access.as_bytes().ct_eq(join.access.as_bytes())) {
        write_frame(
            &mut send,
            &RoomEvent::Denied {
                message: "O convite não corresponde a esta sala.".into(),
            },
        )
        .await?;
        send.finish()?;
        let _ = timeout(Duration::from_secs(2), send.stopped()).await;
        return Ok(());
    }
    let nick = signal::nickname(&join.nick).unwrap_or_else(|| "Janjinha".into());
    let (outbox, mut outbound) = mpsc::channel(QUEUE);
    events.send(Remote::Join { id, nick, outbox }).await?;
    let write = async {
        while let Some(event) = outbound.recv().await {
            write_frame(&mut send, &event).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let read = async {
        loop {
            let command = read_frame(&mut recv).await?;
            events.send(Remote::Command { id, command }).await?;
        }
    };
    let result = tokio::select! { result = write => result, result = read => result };
    connection.close(0u32.into(), b"");
    result
}

async fn write_frame(send: &mut SendStream, message: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(message)?;
    ensure!(bytes.len() <= MAX_FRAME, "Mensagem da sala grande demais.");
    send.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
    send.write_all(&bytes).await?;
    Ok(())
}

async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    let mut header = [0; 4];
    recv.read_exact(&mut header).await?;
    let size = u32::from_be_bytes(header) as usize;
    ensure!(
        (1..=MAX_FRAME).contains(&size),
        "Mensagem da sala com tamanho inválido."
    );
    let mut bytes = vec![0; size];
    recv.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).context("Mensagem da sala inválida.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::Watcher;
    use tokio::time::sleep;

    #[test]
    fn short_invite_round_trips_direct_addresses_and_relay() -> Result<()> {
        let invite = Invite {
            host: EndpointAddr::new(SecretKey::generate().public())
                .with_ip_addr("192.168.0.2:49152".parse()?)
                .with_ip_addr("[2001:db8::2]:49153".parse()?)
                .with_relay_url("https://use1-1.relay.n0.iroh.link./".parse()?),
            access: Uuid::new_v4(),
            lan: false,
        };
        let short = invite.link()?;
        let legacy = format!(
            "{LEGACY_LINK_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&invite)?)
        );
        assert!(
            short.len() < legacy.len() * 2 / 3,
            "{} vs {}",
            short.len(),
            legacy.len()
        );
        let escaped = format!("<{}>", short.replace('_', "\\_").replace('-', "\\-"));
        for link in [short, legacy, escaped] {
            let read = Invite::parse(&link)?;
            assert_eq!(read.host, invite.host);
            assert_eq!(read.access, invite.access);
            assert_eq!(read.lan, invite.lan);
        }
        Ok(())
    }

    #[test]
    fn private_and_cgnat_routes_do_not_support_internet_invites() -> Result<()> {
        for value in ["192.168.0.1:4545", "100.72.64.1:4545", "[fd00::1]:4545"] {
            assert!(!internet_route(&TransportAddr::Ip(value.parse()?)));
        }
        assert!(internet_route(&TransportAddr::Ip(
            "200.160.0.1:4545".parse()?
        )));
        assert!(internet_route(&TransportAddr::Relay(
            "https://use1-1.relay.n0.iroh.link./".parse()?
        )));
        Ok(())
    }

    #[test]
    fn extra_relays_add_built_in_and_runtime_urls_once() -> Result<()> {
        let runtime = " https://sp.relay.example.com, https://rj.relay.example.com ;relay.example";
        let (valid, invalid) = parse_relays(Some("https://sp.relay.example.com"), Some(runtime));
        let expected: Vec<iroh::RelayUrl> = vec![
            "https://sp.relay.example.com".parse()?,
            "https://rj.relay.example.com".parse()?,
        ];
        assert_eq!(valid, expected);
        assert_eq!(invalid, vec!["relay.example".to_owned()]);
        assert_eq!(parse_relays(None, None), (Vec::new(), Vec::new()));
        Ok(())
    }

    #[test]
    fn extra_relays_join_n0s_relays() {
        let map = iroh::defaults::prod::default_relay_map();
        let url: iroh::RelayUrl = "https://sp.relay.example.com".parse().unwrap();
        let config = iroh::RelayConfig::new(url.clone(), None);
        map.insert(url.clone(), std::sync::Arc::new(config));
        assert!(map.contains(&url));
        assert_eq!(map.len(), iroh::defaults::prod::default_relay_map().len() + 1);
    }

    #[test]
    fn hd_profile_images_stay_within_existing_room_message_limit() -> Result<()> {
        use crate::profile::{FULL_AVATAR_BYTES, PROFILE_IMAGE_BYTES};
        let images = ProfileImages::new(
            Some(&vec![1; FULL_AVATAR_BYTES]),
            Some(&vec![1; PROFILE_IMAGE_BYTES - FULL_AVATAR_BYTES]),
        );
        assert!(images.avatar.is_some() && images.banner.is_some());
        let message = RoomEvent::ProfileImages {
            member: Uuid::new_v4(),
            version: Uuid::new_v4(),
            images,
        };
        assert!(serde_json::to_vec(&message)?.len() <= MAX_FRAME);
        Ok(())
    }

    async fn next(room: &mut Room, predicate: impl Fn(&RoomEvent) -> bool) -> RoomEvent {
        timeout(Duration::from_secs(10), async {
            loop {
                if let Some(event) = room.event() {
                    if predicate(&event) {
                        return event;
                    }
                }
                sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .expect("expected room event")
    }

    #[tokio::test]
    async fn room_members_publish_verified_file_addresses() -> Result<()> {
        let log = Diagnostics::default();
        let mut host = Room::create("Sala".into(), "Bia".into(), true, log.clone()).await?;
        let mut guest = Room::join(host.invite_link()?, "Gabi".into(), true, log).await?;
        let endpoint = bind(true, None, &Diagnostics::default()).await?;
        guest.publish_file_contact(&endpoint);
        let id = guest.id;
        let event = next(&mut host, |event| {
            matches!(event, RoomEvent::State { members }
            if members.iter().any(|member| member.id == id && member.file_contact.is_some()))
        })
        .await;
        let RoomEvent::State { mut members } = event else {
            bail!("Lista de participantes ausente.");
        };
        host.validate_file_contacts(&mut members);
        let member = members
            .iter()
            .find(|member| member.id == id)
            .context("Participante ausente")?;
        assert_eq!(
            member
                .file_contact
                .as_ref()
                .map(|contact| contact.address.id),
            Some(endpoint.id())
        );
        let mut impostor = member.clone();
        impostor.id = Uuid::new_v4();
        host.validate_file_contacts(std::slice::from_mut(&mut impostor));
        assert!(impostor.file_contact.is_none());
        guest.close().await;
        host.close().await;
        endpoint.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn members_see_each_others_network_reports() -> Result<()> {
        use janjinha_core::{
            network::{Ipv6Access, NatKind},
            route::Route,
        };

        use crate::network::{PathReport, Verdict};

        let log = Diagnostics::default();
        let mut host = Room::create("Sala".into(), "Bia".into(), true, log.clone()).await?;
        let guest = Room::join(host.invite_link()?, "Gabi".into(), true, log).await?;
        let media = SecretKey::generate().public();
        let friend = SecretKey::generate().public();
        let report = NetworkReport {
            media: Some(media),
            verdict: Some(Verdict {
                udp: true,
                ipv6: Ipv6Access::TunnelOnly,
                nat: NatKind::Hard,
                port: None,
                upstream: None,
            }),
            paths: vec![PathReport {
                to: friend,
                route: Route::Relay,
                rtt_ms: Some(3_100),
                age_s: Some(12),
                goodput_kbps: Some(450),
            }],
            ..Default::default()
        };
        assert!(guest.publish_network(report.clone()));
        let id = guest.id;
        let event = next(&mut host, |event| {
            matches!(event, RoomEvent::State { members }
            if members.iter().any(|member| member.id == id && member.network.is_some()))
        })
        .await;
        let RoomEvent::State { members } = event else {
            bail!("Lista de participantes ausente.");
        };
        let member = members
            .iter()
            .find(|member| member.id == id)
            .context("Participante ausente")?;
        assert_eq!(member.network.as_ref(), Some(&report));
        guest.close().await;
        host.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn profiles_publish_metadata_and_send_images_only_to_the_requester() -> Result<()> {
        let log = Diagnostics::default();
        let mut host = Room::create("Sala".into(), "Bia".into(), true, log.clone()).await?;
        let mut guest = Room::join(host.invite_link()?, "Gabi".into(), true, log).await?;
        let id = guest.id;
        let version = Uuid::new_v4();
        let images = ProfileImages::new(Some(b"avatar"), Some(b"banner"));
        let mut profile = RoomProfile {
            images: Some(version),
            ..Default::default()
        };
        profile.style.bio = "a".repeat(crate::profile::BIO_LIMIT + 1);
        profile.style.font = crate::profile::NickFont::Monospace;
        profile.style.color = Some([25, 150, 90]);
        guest.publish(Vec::new(), "Gabi", &profile, &images);
        let state = next(&mut host, |event| matches!(event, RoomEvent::State { members }
            if members.iter().any(|member| member.id == id && member.profile.images == Some(version)))).await;
        let RoomEvent::State { members } = state else {
            unreachable!()
        };
        let stored = &members
            .iter()
            .find(|member| member.id == id)
            .unwrap()
            .profile;
        assert_eq!(stored.style.bio.chars().count(), crate::profile::BIO_LIMIT);
        assert_eq!(stored.style.font, profile.style.font);
        assert_eq!(stored.style.color, profile.style.color);
        assert!(host.request_profile(id));
        let response = next(&mut host, |event| {
            matches!(event, RoomEvent::ProfileImages { member, version: image_version, .. }
            if *member == id && *image_version == version)
        })
        .await;
        assert!(
            matches!(response, RoomEvent::ProfileImages { images: received, .. } if received == images)
        );
        assert!(
            !std::iter::from_fn(|| guest.event())
                .any(|event| matches!(event, RoomEvent::ProfileImages { .. }))
        );
        guest.publish(
            Vec::new(),
            "Gabi",
            &RoomProfile::default(),
            &ProfileImages::default(),
        );
        next(&mut host, |event| {
            matches!(event, RoomEvent::State { members }
            if members.iter().any(|member| member.id == id && member.profile.is_default()))
        })
        .await;
        Ok(())
    }

    #[tokio::test]
    async fn one_link_shows_existing_and_new_broadcasts_and_routes_only_to_the_target() -> Result<()>
    {
        let log = Diagnostics::default();
        let mut host = Room::create("Jogo".into(), "Lia".into(), true, log.clone()).await?;
        let link = host.invite_link()?;
        let first = LiveStream {
            id: Uuid::new_v4(),
            title: "Tela".into(),
            revision: 0,
        };
        host.publish(
            vec![first.clone()],
            "Lia",
            &RoomProfile::default(),
            &ProfileImages::default(),
        );
        next(&mut host, |packet| matches!(packet, RoomEvent::State { members, .. } if members[0].streams.contains(&first))).await;
        let mut ana = Room::join(link.clone(), "Ana".into(), true, log.clone()).await?;
        let mut bia = Room::join(link, "Bia".into(), true, log).await?;
        next(&mut bia, |packet| matches!(packet, RoomEvent::State { members, .. } if members.len() == 3 && members.iter().any(|item| item.streams.contains(&first)))).await;

        let second = LiveStream {
            id: Uuid::new_v4(),
            title: "Filme".into(),
            revision: 0,
        };
        ana.publish(
            vec![second.clone()],
            "Ana",
            &RoomProfile::default(),
            &ProfileImages::default(),
        );
        next(&mut bia, |packet| matches!(packet, RoomEvent::State { members, .. } if members.iter().any(|item| item.id == ana.id && item.streams.contains(&second)))).await;

        let request = Uuid::new_v4();
        bia.route(
            ana.id,
            PeerMessage::Watch {
                stream: second.id,
                request,
            },
        )?;
        next(&mut ana, |packet| matches!(packet, RoomEvent::Peer { from, message: PeerMessage::Watch { stream, request: id, .. } }
            if *from == bia.id && *stream == second.id && *id == request)).await;
        assert!(
            !std::iter::from_fn(|| host.event())
                .any(|event| matches!(event, RoomEvent::Peer { .. }))
        );
        let departed = ana.id;
        drop(ana);
        next(&mut bia, |packet| matches!(packet, RoomEvent::State { members, .. } if members.len() == 2 && members.iter().all(|item| item.id != departed))).await;
        Ok(())
    }

    #[tokio::test]
    async fn a_saved_room_reopens_with_its_existing_invitation() -> Result<()> {
        let log = Diagnostics::default();
        let room = Room::create("Jogo".into(), "Lia".into(), true, log.clone()).await?;
        let link = room.invite_link()?;
        let saved: RecentRoom = serde_json::from_slice(&serde_json::to_vec(&room.bookmark())?)?;
        assert!(saved.owned());
        room.close().await;

        let mut host = Room::reopen(saved, "Lia".into(), true, log.clone()).await?;
        let mut guest = Room::join(link, "Ana".into(), true, log).await?;
        assert!(host.bookmark().same_room(&guest.bookmark()));
        assert!(!guest.bookmark().owned());
        guest.publish(
            Vec::new(),
            "Bia",
            &RoomProfile::default(),
            &ProfileImages::default(),
        );
        next(&mut host, |event| {
            matches!(event, RoomEvent::State { members, .. }
            if members.iter().any(|member| member.id == guest.id && member.nick == "Bia"))
        })
        .await;
        guest.close().await;
        host.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_saved_room_recovers_when_its_old_port_is_in_use() -> Result<()> {
        let log = Diagnostics::default();
        let room = Room::create("Jogo".into(), "Lia".into(), true, log.clone()).await?;
        let mut saved = room.bookmark();
        room.close().await;
        let occupied = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        let old_port = occupied.local_addr()?.port();
        saved.owner.as_mut().unwrap().ipv4_port = Some(old_port);
        let host = Room::reopen(saved.clone(), "Lia".into(), true, log.clone()).await?;
        let bookmark = host.bookmark();
        assert!(saved.same_room(&bookmark));
        assert_ne!(bookmark.owner.unwrap().ipv4_port, Some(old_port));
        let guest = Room::join(host.invite_link()?, "Bia".into(), true, log).await?;
        guest.close().await;
        host.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_room_requires_its_invitation_secret() -> Result<()> {
        let log = Diagnostics::default();
        let room = Room::create("Jogo".into(), "Lia".into(), true, log.clone()).await?;
        let mut invalid = Invite::parse(&room.invite_link()?)?;
        invalid.access = Uuid::new_v4();
        let error = Room::join(invalid.link()?, "Visitante".into(), true, log)
            .await
            .err()
            .expect("the invalid secret was accepted");
        assert!(error.to_string().contains("O convite não corresponde"));
        Ok(())
    }

    #[tokio::test]
    #[ignore = "uses the public relay over the internet"]
    async fn joins_with_a_relay_address_only() -> Result<()> {
        let log = Diagnostics::default();
        let host = Room::create("Relay".into(), "Lia".into(), false, log.clone()).await?;
        if timeout(JOIN_TIMEOUT, host.endpoint.online()).await.is_err() {
            let failures: Vec<_> = host
                .endpoint
                .home_relay_status()
                .get()
                .into_iter()
                .filter_map(|relay| relay.last_error().map(|error| format!("{error:#}")))
                .collect();
            bail!(
                "O relay público não ficou disponível · {}",
                failures.join(" / ")
            );
        }
        let mut invite = Invite::parse(&host.invite_link()?)?;
        invite.host.addrs.retain(|address| address.is_relay());
        assert!(!invite.host.addrs.is_empty());
        let mut guest = Room::join(invite.link()?, "Bia".into(), false, log).await?;
        next(
            &mut guest,
            |packet| matches!(packet, RoomEvent::State { members, .. } if members.len() == 2),
        )
        .await;
        Ok(())
    }
}
