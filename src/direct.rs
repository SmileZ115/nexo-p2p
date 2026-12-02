use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use eframe::egui;
use iroh::{
    Endpoint, EndpointAddr, EndpointId, SecretKey,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::{
    fs::{self, File},
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::timeout,
};
use uuid::Uuid;

const ALPN: &[u8] = b"janjinha/amigos/1";
const PREFIX: &str = "janjinha://amigo/1/";
const SETUP: Duration = Duration::from_secs(20);
const APPROVAL: Duration = Duration::from_secs(120);
const STALL: Duration = Duration::from_secs(35);
const FRAME: usize = 12 * 1024;
const CHUNK: usize = 64 * 1024;
pub const MAX_ACTIVE: usize = 8;

pub fn message_text(value: &str) -> Option<String> {
    let text: String = value
        .trim()
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(1500)
        .collect();
    (!text.trim().is_empty()).then_some(text)
}

#[derive(Clone, Deserialize, Serialize)]
pub struct Contact {
    pub address: EndpointAddr,
    pub nick: String,
}

impl Contact {
    pub fn code(address: EndpointAddr, nick: &str) -> Result<String> {
        let contact = Self {
            address,
            nick: nick.to_owned(),
        };
        Ok(format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&contact)?)
        ))
    }

    pub fn parse(code: &str) -> Result<Self> {
        let code = code
            .trim()
            .strip_prefix(PREFIX)
            .context("Cole um código de amigo do Janjinha.")?;
        ensure!(code.len() <= FRAME, "Código de amigo grande demais.");
        let mut contact: Self = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(code)?)?;
        contact.nick =
            crate::signal::nickname(&contact.nick).context("Nick inválido no código.")?;
        // Routes are resolved again by Iroh when addresses from the code are stale.
        ensure!(
            contact.address.addrs.len() <= 32,
            "Código de amigo inválido."
        );
        Ok(contact)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Request {
    Message {
        id: Uuid,
        text: String,
    },
    File {
        name: String,
        bytes: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        room: Option<Uuid>,
    },
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Accepted,
    Declined,
    Saved,
}

pub enum Event {
    Message {
        peer: EndpointId,
        id: Uuid,
        text: String,
        ack: oneshot::Sender<bool>,
    },
    Offer {
        room: Option<Uuid>,
        peer: EndpointId,
        id: Uuid,
        name: String,
        bytes: u64,
        decision: oneshot::Sender<Option<PathBuf>>,
        cancel: oneshot::Sender<()>,
        progress: Progress,
    },
    Finished {
        room: Option<Uuid>,
        peer: EndpointId,
        id: Uuid,
        result: Result<PathBuf>,
    },
}

pub type Progress = Arc<AtomicU64>;
pub type Trusted = Arc<RwLock<HashSet<EndpointId>>>;
pub type RoomTrust = Arc<RwLock<Option<(Uuid, HashSet<EndpointId>)>>>;

#[derive(Clone)]
pub struct Inbox {
    pub tx: mpsc::Sender<Event>,
    pub ctx: egui::Context,
    pub room: RoomTrust,
}

impl Inbox {
    async fn send(&self, event: Event) -> Result<()> {
        self.tx.send(event).await?;
        self.ctx.request_repaint();
        Ok(())
    }
}

pub async fn bind(key: SecretKey, lan: bool) -> Result<Endpoint> {
    let endpoint = Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(vec![ALPN.to_vec()])
        .relay_mode(if lan {
            iroh::RelayMode::Disabled
        } else {
            crate::room::internet_relays()
        })
        .transport_config(
            iroh::endpoint::QuicTransportConfig::builder()
                .keep_alive_interval(Duration::from_secs(10))
                .build(),
        );
    let endpoint = if lan {
        // A LAN-only session has no use for a router port open to the Internet.
        endpoint.portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
    } else {
        endpoint
            .dns_resolver(crate::room::hybrid_dns_resolver())
            .proxy_from_env()
            .address_lookup(iroh::address_lookup::DnsAddressLookup::n0_dns())
            .address_lookup(iroh::address_lookup::PkarrResolver::n0_dns())
            .address_lookup(iroh::address_lookup::PkarrPublisher::n0_dns())
    };
    Ok(endpoint.bind().await?)
}

pub async fn listen(endpoint: Endpoint, trusted: Trusted, inbox: Inbox) {
    let mut peers = JoinSet::new();
    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break; };
                if peers.len() >= MAX_ACTIVE {
                    incoming.refuse();
                    continue;
                }
                let trusted = trusted.clone();
                let inbox = inbox.clone();
                peers.spawn(async move {
                    if let Ok(Ok(connection)) = timeout(SETUP, incoming).await {
                        let _ = receive(connection, trusted, inbox).await;
                    }
                });
            }
            _ = peers.join_next(), if !peers.is_empty() => {}
        }
    }
}

async fn receive(connection: Connection, trusted: Trusted, inbox: Inbox) -> Result<()> {
    let peer = connection.remote_id();
    let friend = trusted.read().is_ok_and(|friends| friends.contains(&peer));
    let room_scope = inbox.room.read().ok().and_then(|current| {
        let (scope, members) = current.as_ref()?;
        members.contains(&peer).then_some(*scope)
    });
    ensure!(friend || room_scope.is_some(), "Contato desconhecido.");
    let (mut send, mut recv) = timeout(SETUP, connection.accept_bi()).await??;
    match read_frame(&mut recv).await? {
        Request::Message { id, text } => {
            ensure!(friend, "Mensagens diretas exigem um amigo.");
            let text = message_text(&text).context("Mensagem vazia.")?;
            let (ack, accepted) = oneshot::channel();
            inbox
                .send(Event::Message {
                    peer,
                    id,
                    text,
                    ack,
                })
                .await?;
            let saved = timeout(SETUP, accepted).await??;
            write_frame(
                &mut send,
                &if saved { Reply::Saved } else { Reply::Declined },
            )
            .await?;
        }
        Request::File { name, bytes, room } => {
            ensure!(
                room.map_or(friend, |scope| Some(scope) == room_scope),
                "Oferta fora da sala."
            );
            let name = safe_name(&name)?.to_owned();
            let (decision, choice) = oneshot::channel();
            let (cancel, cancelled) = oneshot::channel();
            let id = Uuid::new_v4();
            let progress = Progress::default();
            inbox
                .send(Event::Offer {
                    room,
                    peer,
                    id,
                    name,
                    bytes,
                    decision,
                    cancel,
                    progress: progress.clone(),
                })
                .await?;
            let result = tokio::select! {
                result = accept_file(&mut send, &mut recv, choice, bytes, &progress) => result,
                _ = connection.closed() => Err(anyhow::anyhow!("Conexão interrompida ou envio cancelado.")),
                _ = cancelled => {
                    connection.close(0u32.into(), b"");
                    Err(anyhow::anyhow!("Recebimento cancelado."))
                },
            };
            let result = result.and_then(|(partial, path)| partial.publish(path));
            if result.is_ok() {
                let _ = write_frame(&mut send, &Reply::Saved).await;
            }
            inbox
                .send(Event::Finished {
                    room,
                    peer,
                    id,
                    result,
                })
                .await?;
        }
    }
    send.finish()?;
    let _ = timeout(SETUP, send.stopped()).await;
    Ok(())
}

async fn dial(endpoint: Endpoint, address: EndpointAddr) -> Result<Connection> {
    timeout(SETUP, endpoint.connect(address, ALPN))
        .await
        .context("O amigo não respondeu. Confirme se ele está online.")?
        .context("Não foi possível conectar. Confirme se os dois adicionaram os códigos de amigo.")
}

pub async fn send_message(
    endpoint: Endpoint,
    target: EndpointAddr,
    id: Uuid,
    text: String,
) -> Result<()> {
    let connection = dial(endpoint, target).await?;
    let (mut send, mut recv) = connection.open_bi().await?;
    write_frame(&mut send, &Request::Message { id, text }).await?;
    send.finish()?;
    ensure!(
        read_frame::<Reply>(&mut recv).await? == Reply::Saved,
        "A mensagem não foi salva pelo destinatário."
    );
    Ok(())
}

pub async fn send_file(
    endpoint: Endpoint,
    target: EndpointAddr,
    path: PathBuf,
    progress: Progress,
    size: Progress,
    room: Option<Uuid>,
) -> Result<()> {
    ensure!(
        fs::metadata(&path).await?.is_file(),
        "Selecione um arquivo regular."
    );
    let mut file = File::open(&path)
        .await
        .context("Não foi possível abrir o arquivo.")?;
    let metadata = file.metadata().await?;
    ensure!(metadata.is_file(), "Selecione um arquivo regular.");
    let bytes = metadata.len();
    size.store(bytes, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("Nome de arquivo inválido.")?;
    let name = safe_name(name)?.to_owned();
    let connection = dial(endpoint, target).await?;
    // Closing the connection on cancellation also releases offers awaiting a decision.
    let connection = CloseOnDrop(connection);
    let (mut send, mut recv) = connection.0.open_bi().await?;
    write_frame(&mut send, &Request::File { name, bytes, room }).await?;
    let answer = timeout(APPROVAL + SETUP, read_message::<Reply>(&mut recv))
        .await
        .context("O amigo não respondeu à oferta.")??;
    ensure!(
        answer == Reply::Accepted,
        "O amigo recusou o arquivo ou a oferta expirou."
    );

    let mut digest = blake3::Hasher::new();
    let mut buffer = vec![0; CHUNK];
    let mut sent = 0;
    while sent < bytes {
        let len = (bytes - sent).min(CHUNK as u64) as usize;
        file.read_exact(&mut buffer[..len])
            .await
            .context("O arquivo mudou durante o envio.")?;
        digest.update(&buffer[..len]);
        send_bytes(&mut send, &buffer[..len]).await?;
        sent += len as u64;
        progress.store(sent, Ordering::Relaxed);
    }
    send_bytes(&mut send, digest.finalize().as_bytes()).await?;
    send.finish()?;
    ensure!(
        read_frame::<Reply>(&mut recv).await? == Reply::Saved,
        "O destinatário não confirmou a integridade do arquivo."
    );
    Ok(())
}

struct CloseOnDrop(Connection);
impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close(0u32.into(), b"");
    }
}

async fn accept_file(
    send: &mut SendStream,
    recv: &mut RecvStream,
    choice: oneshot::Receiver<Option<PathBuf>>,
    bytes: u64,
    progress: &Progress,
) -> Result<(PartialFile, PathBuf)> {
    let choice = timeout(APPROVAL, choice)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten();
    let Some(path) = choice else {
        write_frame(send, &Reply::Declined).await?;
        bail!("Oferta recusada ou expirada.");
    };
    let (temporary, file) = match PartialFile::open(&path) {
        Ok(value) => value,
        Err(error) => {
            let _ = write_frame(send, &Reply::Declined).await;
            return Err(error);
        }
    };
    write_frame(send, &Reply::Accepted).await?;
    receive_file(recv, file, bytes, progress).await?;
    Ok((temporary, path))
}

async fn receive_file(
    recv: &mut RecvStream,
    mut file: File,
    bytes: u64,
    progress: &Progress,
) -> Result<()> {
    let mut buffer = vec![0; CHUNK];
    let mut received = 0;
    let mut hash = blake3::Hasher::new();
    while received < bytes {
        let len = (bytes - received).min(CHUNK as u64) as usize;
        receive_bytes(recv, &mut buffer[..len]).await?;
        hash.update(&buffer[..len]);
        file.write_all(&buffer[..len]).await?;
        received += len as u64;
        progress.store(received, Ordering::Relaxed);
    }
    let mut expected = [0; 32];
    receive_bytes(recv, &mut expected).await?;
    let eof = timeout(STALL, recv.read(&mut [0; 1])).await??;
    ensure!(
        eof.is_none() && hash.finalize().as_bytes() == &expected,
        "O arquivo falhou na verificação BLAKE3."
    );
    file.sync_all().await?;
    Ok(())
}

struct PartialFile(PathBuf);

impl PartialFile {
    fn open(target: &Path) -> Result<(Self, File)> {
        ensure!(
            target.is_absolute() && target.file_name().is_some(),
            "Escolha um caminho de destino absoluto."
        );
        ensure!(
            !target.try_exists()?,
            "Já existe um arquivo no caminho escolhido."
        );
        let temporary = target.with_file_name(format!(".janjinha-{}.partial", Uuid::new_v4()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&temporary)?;
        Ok((Self(temporary), File::from_std(file)))
    }

    fn publish(self, path: PathBuf) -> Result<PathBuf> {
        // The destination is created atomically without replacing existing files.
        std::fs::hard_link(&self.0, &path).context(
            "Não foi possível salvar no destino. Confira se a pasta suporta hard links e se o arquivo já existe.",
        )?;
        Ok(path)
    }
}

impl Drop for PartialFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn safe_name(name: &str) -> Result<&str> {
    ensure!(
        !name.trim().is_empty()
            && name.len() <= 255
            && name != "."
            && name != ".."
            && !name.chars().any(|ch| ch.is_control()
                || matches!(ch, '/' | '\\' | ':' | '|' | '<' | '>' | '*' | '?' | '"')),
        "Nome do arquivo inválido ou incompatível."
    );
    Ok(name)
}

async fn send_bytes(send: &mut SendStream, data: &[u8]) -> Result<()> {
    timeout(STALL, send.write_all(data))
        .await
        .context("O envio ficou sem resposta.")??;
    Ok(())
}

async fn receive_bytes(recv: &mut RecvStream, data: &mut [u8]) -> Result<()> {
    timeout(STALL, recv.read_exact(data))
        .await
        .context("O recebimento ficou sem resposta.")??;
    Ok(())
}

async fn write_frame(send: &mut SendStream, data: &impl Serialize) -> Result<()> {
    let data = serde_json::to_vec(data)?;
    ensure!(data.len() <= FRAME, "Mensagem P2P grande demais.");
    send_bytes(send, &(data.len() as u32).to_be_bytes()).await?;
    send_bytes(send, &data).await
}

async fn read_frame<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    timeout(STALL, read_message(recv))
        .await
        .context("O outro aplicativo ficou sem resposta.")?
}

async fn read_message<T: DeserializeOwned>(recv: &mut RecvStream) -> Result<T> {
    let mut prefix = [0; 4];
    recv.read_exact(&mut prefix).await?;
    let len = u32::from_be_bytes(prefix) as usize;
    ensure!(
        (1..=FRAME).contains(&len),
        "Mensagem P2P com tamanho inválido."
    );
    let mut buffer = vec![0; len];
    recv.read_exact(&mut buffer).await?;
    Ok(serde_json::from_slice(&buffer)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn trusted_friends_can_message_and_transfer_multiple_chunks() -> Result<()> {
        let sender = bind(SecretKey::generate(), true).await?;
        let receiver = bind(SecretKey::generate(), true).await?;
        let code = Contact::code(receiver.addr(), "Bia")?;
        let contact = Contact::parse(&code)?;
        assert_eq!(contact.address.id, receiver.id());

        let root = std::env::temp_dir().join(format!("janjinha-transfer-{}", Uuid::new_v4()));
        fs::create_dir(&root).await?;
        let result = transfer_test(&sender, &receiver, contact.address, &root).await;
        fs::remove_dir_all(&root).await?;
        sender.close().await;
        receiver.close().await;
        result
    }

    async fn transfer_test(
        sender: &Endpoint,
        receiver: &Endpoint,
        address: EndpointAddr,
        root: &Path,
    ) -> Result<()> {
        let (tx, mut events) = mpsc::channel(8);
        let trusted = Arc::new(RwLock::new(HashSet::from([sender.id()])));
        let listener = tokio::spawn(listen(
            receiver.clone(),
            trusted,
            Inbox {
                tx,
                ctx: egui::Context::default(),
                room: RoomTrust::default(),
            },
        ));
        let id = Uuid::new_v4();
        let message = tokio::spawn(send_message(
            sender.clone(),
            address.clone(),
            id,
            "Oi".into(),
        ));
        let Some(Event::Message {
            peer,
            id: received,
            text,
            ack,
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Mensagem P2P ausente.");
        };
        assert_eq!((peer, received, text.as_str()), (sender.id(), id, "Oi"));
        let _ = ack.send(true);
        message.await??;

        let contents: Vec<_> = (0..CHUNK * 4 + 123)
            .map(|index| (index % 237) as u8)
            .collect();
        let input = root.join("origem.bin");
        let output = root.join("recebido.bin");
        fs::write(&input, &contents).await?;
        let progress = Progress::default();
        let size = Progress::default();
        let outgoing = tokio::spawn(send_file(
            sender.clone(),
            address.clone(),
            input.clone(),
            progress.clone(),
            size.clone(),
            None,
        ));
        let Some(Event::Offer {
            peer,
            name,
            bytes,
            decision,
            cancel,
            ..
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Oferta P2P ausente.");
        };
        assert_eq!(
            (peer, name.as_str(), bytes),
            (sender.id(), "origem.bin", contents.len() as u64)
        );
        assert!(decision.send(Some(output.clone())).is_ok());
        let Some(Event::Finished { result, .. }) = timeout(SETUP, events.recv()).await? else {
            bail!("Recebimento pendente.");
        };
        assert_eq!(result?, output);
        outgoing.await??;
        assert_eq!(
            progress.load(Ordering::Relaxed),
            size.load(Ordering::Relaxed)
        );
        assert_eq!(fs::read(&output).await?, contents);
        drop(cancel);

        let outgoing = tokio::spawn(send_file(
            sender.clone(),
            address,
            input,
            Progress::default(),
            Progress::default(),
            None,
        ));
        let Some(Event::Offer {
            decision, cancel, ..
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Oferta ausente.");
        };
        assert!(decision.send(None).is_ok());
        let Some(Event::Finished { result, .. }) = timeout(SETUP, events.recv()).await? else {
            bail!("Recusa ausente.");
        };
        assert!(result.is_err());
        assert!(outgoing.await?.is_err());
        drop(cancel);
        listener.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_room_member_can_send_files_without_dm_access() -> Result<()> {
        let sender = bind(SecretKey::generate(), true).await?;
        let receiver = bind(SecretKey::generate(), true).await?;
        let (tx, mut events) = mpsc::channel(8);
        let scope = Uuid::new_v4();
        let room = Arc::new(RwLock::new(Some((scope, HashSet::from([sender.id()])))));
        let listener = tokio::spawn(listen(
            receiver.clone(),
            Trusted::default(),
            Inbox {
                tx,
                ctx: egui::Context::default(),
                room,
            },
        ));
        assert!(
            send_message(
                sender.clone(),
                receiver.addr(),
                Uuid::new_v4(),
                "teste".into()
            )
            .await
            .is_err()
        );

        let root = std::env::temp_dir().join(format!("janjinha-room-files-{}", Uuid::new_v4()));
        fs::create_dir(&root).await?;
        let input = root.join("origem.bin");
        let output = root.join("recebido.bin");
        fs::write(&input, b"arquivo na sala").await?;
        let outgoing = tokio::spawn(send_file(
            sender.clone(),
            receiver.addr(),
            input,
            Progress::default(),
            Progress::default(),
            Some(scope),
        ));
        let Some(Event::Offer {
            room,
            decision,
            cancel,
            ..
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Oferta ausente.");
        };
        assert_eq!(room, Some(scope));
        assert!(decision.send(Some(output.clone())).is_ok());
        let Some(Event::Finished { result, .. }) = timeout(SETUP, events.recv()).await? else {
            bail!("Recebimento ausente.");
        };
        assert_eq!(result?, output);
        outgoing.await??;
        assert_eq!(fs::read(output).await?, b"arquivo na sala");
        drop(cancel);
        fs::remove_dir_all(root).await?;
        listener.abort();
        Ok(())
    }

    #[tokio::test]
    async fn a_recipient_can_cancel_an_accepted_transfer() -> Result<()> {
        let sender = bind(SecretKey::generate(), true).await?;
        let receiver = bind(SecretKey::generate(), true).await?;
        let (tx, mut events) = mpsc::channel(8);
        let trusted = Arc::new(RwLock::new(HashSet::from([sender.id()])));
        let listener = tokio::spawn(listen(
            receiver.clone(),
            trusted,
            Inbox {
                tx,
                ctx: egui::Context::default(),
                room: RoomTrust::default(),
            },
        ));
        let connection = dial(sender.clone(), receiver.addr()).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        write_frame(
            &mut send,
            &Request::File {
                name: "teste.bin".into(),
                bytes: 2,
                room: None,
            },
        )
        .await?;
        let Some(Event::Offer {
            decision, cancel, ..
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Oferta ausente.");
        };
        let root = std::env::temp_dir().join(format!("janjinha-cancel-{}", Uuid::new_v4()));
        fs::create_dir(&root).await?;
        assert!(decision.send(Some(root.join("cancelado.bin"))).is_ok());
        assert_eq!(read_frame::<Reply>(&mut recv).await?, Reply::Accepted);
        send_bytes(&mut send, &[1]).await?;
        assert!(cancel.send(()).is_ok());
        let Some(Event::Finished { result, .. }) = timeout(SETUP, events.recv()).await? else {
            bail!("Cancelamento ausente.");
        };
        assert!(result.unwrap_err().to_string().contains("cancelado"));
        assert!(fs::read_dir(&root).await?.next_entry().await?.is_none());
        fs::remove_dir(&root).await?;
        listener.abort();
        Ok(())
    }

    #[tokio::test]
    async fn invalid_blake3_does_not_publish_partial_file() -> Result<()> {
        let sender = bind(SecretKey::generate(), true).await?;
        let receiver = bind(SecretKey::generate(), true).await?;
        let (tx, mut events) = mpsc::channel(8);
        let trusted = Arc::new(RwLock::new(HashSet::from([sender.id()])));
        let listener = tokio::spawn(listen(
            receiver.clone(),
            trusted,
            Inbox {
                tx,
                ctx: egui::Context::default(),
                room: RoomTrust::default(),
            },
        ));
        let connection = dial(sender.clone(), receiver.addr()).await?;
        let (mut send, mut recv) = connection.open_bi().await?;
        write_frame(
            &mut send,
            &Request::File {
                name: "teste.bin".into(),
                bytes: 2,
                room: None,
            },
        )
        .await?;
        let Some(Event::Offer {
            decision, cancel, ..
        }) = timeout(SETUP, events.recv()).await?
        else {
            bail!("Oferta ausente.");
        };
        let output = std::env::temp_dir().join(format!("janjinha-invalid-{}", Uuid::new_v4()));
        assert!(decision.send(Some(output.clone())).is_ok());
        assert_eq!(read_frame::<Reply>(&mut recv).await?, Reply::Accepted);
        send_bytes(&mut send, &[0; 34]).await?;
        send.finish()?;
        let Some(Event::Finished { result, .. }) = timeout(SETUP, events.recv()).await? else {
            bail!("Resultado ausente.");
        };
        assert!(result.unwrap_err().to_string().contains("BLAKE3"));
        assert!(!output.exists());
        drop(cancel);
        listener.abort();
        Ok(())
    }
}
