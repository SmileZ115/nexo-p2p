use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use eframe::egui::{self, RichText};
use iroh::{Endpoint, EndpointId, SecretKey};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
};
use uuid::Uuid;

use super::{
    Desktop, Event, avatar,
    style::{Icon, icon},
};
use crate::{
    direct::{self, Contact, Progress, Trusted},
    preferences::{read_config, write_config},
};

const BOOK: &str = "amigos.json";
const KEY: &str = "identidade-amigos.json";
const ACCOUNT: &str = "conta-diretorio.json";
const HISTORY: usize = 100;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
struct Book {
    contacts: BTreeMap<EndpointId, Contact>,
    messages: BTreeMap<EndpointId, Vec<Message>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Message {
    id: Uuid,
    text: String,
    outgoing: bool,
}

enum Transfer {
    Incoming {
        name: String,
        bytes: u64,
        path: String,
        choice: Option<oneshot::Sender<Option<PathBuf>>>,
        cancel: Option<oneshot::Sender<()>>,
        progress: Progress,
        since: Instant,
    },
    Outgoing {
        path: PathBuf,
        size: Progress,
        progress: Progress,
        since: Instant,
        task: AbortHandle,
    },
    Done(String),
    Failed(String),
}

pub(super) struct Friends {
    open: bool,
    account: Option<(EndpointId, String)>,
    username: String,
    directory_busy: bool,
    book: Book,
    trusted: Trusted,
    endpoint: Option<Endpoint>,
    starting: bool,
    listener: Option<AbortHandle>,
    inbox: mpsc::Receiver<direct::Event>,
    inbox_tx: mpsc::Sender<direct::Event>,
    selected: Option<EndpointId>,
    unread: BTreeSet<EndpointId>,
    code: String,
    draft: String,
    message_pending: bool,
    pending_id: Option<(EndpointId, String, Uuid)>,
    picking: bool,
    room_trust: direct::RoomTrust,
    room: Option<Uuid>,
    room_peers: Vec<(String, iroh::EndpointAddr)>,
    room_open: bool,
    room_target: Option<EndpointId>,
    files: BTreeMap<(Option<Uuid>, EndpointId, Uuid), Transfer>,
    error: Option<String>,
}

impl Friends {
    pub fn load() -> Self {
        let book: Book = read_config(BOOK);
        let trusted = Trusted::default();
        if let Ok(mut peers) = trusted.write() {
            peers.extend(book.contacts.keys().copied());
        }
        let (inbox_tx, inbox) = mpsc::channel(32);
        Self {
            open: false,
            account: read_config(ACCOUNT),
            username: String::new(),
            directory_busy: false,
            book,
            trusted,
            endpoint: None,
            starting: false,
            listener: None,
            inbox,
            inbox_tx,
            selected: None,
            unread: BTreeSet::new(),
            code: String::new(),
            draft: String::new(),
            message_pending: false,
            pending_id: None,
            picking: false,
            room_trust: Default::default(),
            room: None,
            room_peers: Vec::new(),
            room_open: false,
            room_target: None,
            files: BTreeMap::new(),
            error: None,
        }
    }

    pub fn should_listen(&self) -> bool {
        self.account.is_some() || !self.book.contacts.is_empty()
    }

    pub fn blocks_participants(&self) -> bool {
        self.open || self.room_open
    }

    fn save_contact(&mut self, contact: Contact) -> Result<()> {
        let id = contact.address.id;
        ensure!(
            self.endpoint.as_ref().is_some_and(|ep| ep.id() != id),
            "Aguarde a rede ou cole o código de outra pessoa."
        );
        ensure!(
            self.book.contacts.len() < 100 || self.book.contacts.contains_key(&id),
            "A lista de amigos está cheia."
        );
        let old = self.book.contacts.insert(id, contact);
        if let Err(error) = write_config(BOOK, &self.book) {
            if let Some(old) = old {
                self.book.contacts.insert(id, old);
            } else {
                self.book.contacts.remove(&id);
            }
            return Err(error.into());
        }
        if let Ok(mut peers) = self.trusted.write() {
            peers.insert(id);
        }
        self.selected = Some(id);
        Ok(())
    }

    fn store_message(&mut self, peer: EndpointId, message: Message) -> Result<()> {
        ensure!(
            self.book.contacts.contains_key(&peer),
            "Contato desconhecido."
        );
        let history = self.book.messages.entry(peer).or_default();
        if history
            .iter()
            .any(|old| old.id == message.id && old.outgoing == message.outgoing)
        {
            return Ok(());
        }
        let oldest = (history.len() >= HISTORY).then(|| history.remove(0));
        history.push(message);
        if let Err(error) = write_config(BOOK, &self.book) {
            if let Some(history) = self.book.messages.get_mut(&peer) {
                history.pop();
                if let Some(oldest) = oldest {
                    history.insert(0, oldest);
                }
            }
            return Err(error.into());
        }
        Ok(())
    }

    pub fn poll(&mut self) {
        while let Ok(event) = self.inbox.try_recv() {
            match event {
                direct::Event::Message {
                    peer,
                    id,
                    text,
                    ack,
                } => {
                    let result = self.store_message(
                        peer,
                        Message {
                            id,
                            text,
                            outgoing: false,
                        },
                    );
                    let _ = ack.send(result.is_ok());
                    match result {
                        Ok(()) if !self.open || self.selected != Some(peer) => {
                            self.unread.insert(peer);
                        }
                        Ok(()) => {}
                        Err(error) => self.error = Some(error.to_string()),
                    }
                }
                direct::Event::Offer {
                    room,
                    peer,
                    id,
                    name,
                    bytes,
                    decision,
                    cancel,
                    progress,
                } => {
                    if room.is_some() && room != self.room {
                        continue;
                    }
                    if room.is_some() {
                        self.room_open = true;
                    }
                    self.prune_files();
                    self.files.insert(
                        (room, peer, id),
                        Transfer::Incoming {
                            path: download_path(&name),
                            name,
                            bytes,
                            choice: Some(decision),
                            cancel: Some(cancel),
                            progress,
                            since: Instant::now(),
                        },
                    );
                }
                direct::Event::Finished {
                    room,
                    peer,
                    id,
                    result,
                } => {
                    let result = result.map(|path| format!("Arquivo salvo em {}", path.display()));
                    self.finish_file(room, peer, id, result);
                }
            }
        }
    }

    pub fn finish_file(
        &mut self,
        room: Option<Uuid>,
        peer: EndpointId,
        id: Uuid,
        result: Result<String>,
    ) {
        if room.is_some() && room != self.room {
            return;
        }
        self.files.insert(
            (room, peer, id),
            match result {
                Ok(message) => Transfer::Done(message),
                Err(error) => Transfer::Failed(error.to_string()),
            },
        );
    }

    fn prune_files(&mut self) {
        if self.files.len() >= 24 {
            self.files
                .retain(|_, file| !matches!(file, Transfer::Done(_) | Transfer::Failed(_)));
        }
    }
}

impl Drop for Friends {
    fn drop(&mut self) {
        if let Some(listener) = self.listener.take() {
            listener.abort();
        }
        for transfer in self.files.values() {
            if let Transfer::Outgoing { task, .. } = transfer {
                task.abort();
            }
        }
    }
}

impl Desktop {
    pub(super) fn start_friends(&mut self, ctx: &egui::Context) {
        if self.friends.endpoint.is_some() || self.friends.starting {
            return;
        }
        self.friends.starting = true;
        let lan = self.host.options.lan;
        self.submit(ctx, async move {
            let result = async {
                let key: SecretKey = match read_config::<Option<SecretKey>>(KEY) {
                    Some(key) => key,
                    None => {
                        let key = SecretKey::generate();
                        write_config(KEY, &key)?;
                        key
                    }
                };
                direct::bind(key, lan).await
            }
            .await;
            Event::FriendsReady(result)
        });
    }

    pub(super) fn finish_friends(&mut self, ctx: &egui::Context, result: Result<Endpoint>) {
        self.friends.starting = false;
        match result {
            Ok(endpoint) => {
                let task = self.runtime.spawn(direct::listen(
                    endpoint.clone(),
                    self.friends.trusted.clone(),
                    direct::Inbox {
                        tx: self.friends.inbox_tx.clone(),
                        ctx: ctx.clone(),
                        room: self.friends.room_trust.clone(),
                    },
                ));
                self.friends.listener = Some(task.abort_handle());
                self.friends.endpoint = Some(endpoint);
                self.friends.error = None;
            }
            Err(error) => self.friends.error = Some(error.to_string()),
        }
    }

    pub(super) fn friend_actions(&mut self, ui: &mut egui::Ui) {
        let pending = self
            .friends
            .files
            .values()
            .filter(|file| {
                matches!(
                    file,
                    Transfer::Incoming {
                        choice: Some(_),
                        ..
                    }
                )
            })
            .count();
        let unread = self.friends.unread.len();
        let label = if pending + unread == 0 {
            "Amigos".into()
        } else {
            format!("Amigos · {unread} conversa(s) · {pending} oferta(s) de arquivo")
        };
        if icon(
            ui,
            Icon::Participants,
            &label,
            self.friends.open || pending + unread > 0,
        )
        .clicked()
        {
            self.friends.open = !self.friends.open;
            if self.friends.open {
                self.start_friends(ui.ctx());
            }
        }
    }

    pub(super) fn friends_window(&mut self, ctx: &egui::Context) {
        if !self.friends.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Amigos e mensagens diretas")
            .open(&mut open)
            .default_width(510.0)
            .collapsible(false)
            .show(ctx, |ui| {
                let max_height = (ctx.screen_rect().height() - 120.0).max(250.0);
                egui::ScrollArea::vertical()
                    .max_height(max_height)
                    .show(ui, |ui| {
                        self.friend_contacts(ui);
                        if let Some(peer) = self.friends.selected {
                            self.friends.unread.remove(&peer);
                            self.friend_conversation(ui, peer);
                        }
                        self.friend_transfers(ui);
                        if let Some(error) = &self.friends.error {
                            ui.colored_label(ui.visuals().error_fg_color, error);
                        }
                    });
            });
        self.friends.open = open;
    }

    pub(super) fn finish_account(&mut self, result: Result<(EndpointId, String)>) {
        self.friends.directory_busy = false;
        let result = result.and_then(|account| {
            write_config(ACCOUNT, &account)?;
            self.friends.username = format!("@{}", account.1);
            self.friends.account = Some(account);
            Ok(())
        });
        self.friends.error = result.err().map(|error| error.to_string());
    }

    pub(super) fn finish_contact_lookup(&mut self, result: Result<Contact>) {
        self.friends.directory_busy = false;
        let result = result.and_then(|contact| self.friends.save_contact(contact));
        self.friends.error = result.err().map(|error| error.to_string());
        if self.friends.error.is_none() {
            self.friends.code.clear();
        }
    }

    fn account_controls(&mut self, ui: &mut egui::Ui) {
        if self.host.options.lan {
            return;
        }
        let Some(endpoint) = self.friends.endpoint.clone() else {
            return;
        };
        let account = self
            .friends
            .account
            .clone()
            .filter(|(key, _)| endpoint.id() == *key);
        if let Some((_, username)) = &account {
            ui.strong(format!("@{username}"));
        }
        ui.horizontal(|ui| {
            let name = if let Some((_, name)) = &account {
                name.clone()
            } else {
                ui.add(
                    egui::TextEdit::singleline(&mut self.friends.username)
                        .char_limit(25)
                        .hint_text("@seu_username"),
                );
                self.friends.username.clone()
            };
            let label = if account.is_some() {
                "Revalidar conta"
            } else {
                "Registrar @username"
            };
            if ui
                .add_enabled(
                    !self.friends.directory_busy && !name.trim().is_empty(),
                    egui::Button::new(label),
                )
                .clicked()
            {
                let key = endpoint.secret_key().clone();
                self.friends.directory_busy = true;
                self.submit(ui.ctx(), async move {
                    Event::AccountRegistered(
                        tokio::task::spawn_blocking(move || {
                            let username = crate::directory::register(&name, &key)?;
                            Ok((key.public(), username))
                        })
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result),
                    )
                });
            }
        });
    }

    fn add_contact(&mut self, ctx: &egui::Context) {
        let input = self.friends.code.trim().to_owned();
        if input.starts_with('@') && !self.host.options.lan {
            self.friends.directory_busy = true;
            self.submit(ctx, async move {
                let result = tokio::task::spawn_blocking(move || crate::directory::lookup(&input))
                    .await
                    .map_err(anyhow::Error::from)
                    .and_then(|result| result);
                Event::ContactFound(result)
            });
        } else {
            self.finish_contact_lookup(Contact::parse(&input));
        }
    }

    fn friend_contacts(&mut self, ui: &mut egui::Ui) {
        ui.label("Os dois precisam se adicionar e estar online para conversar ou enviar arquivos.");
        self.account_controls(ui);
        if let Some(endpoint) = self.friends.endpoint.as_ref() {
            if ui.button("Copiar meu código de amigo").clicked() {
                match Contact::code(endpoint.addr(), &self.preferences.nick) {
                    Ok(code) => ui.ctx().copy_text(code),
                    Err(error) => self.friends.error = Some(error.to_string()),
                }
            }
        } else if self.friends.starting {
            ui.spinner();
        } else if ui.button("Conectar rede de amigos").clicked() {
            self.start_friends(ui.ctx());
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.friends.code)
                    .hint_text(if self.host.options.lan {
                        "Código do amigo"
                    } else {
                        "@username ou código do amigo"
                    })
                    .char_limit(12 * 1024),
            );
            if ui
                .add_enabled(
                    self.friends.endpoint.is_some()
                        && !self.friends.directory_busy
                        && !self.friends.code.trim().is_empty(),
                    egui::Button::new("Adicionar"),
                )
                .clicked()
            {
                self.add_contact(ui.ctx());
            }
        });
        if self.friends.directory_busy {
            ui.spinner();
        }
        ui.horizontal_wrapped(|ui| {
            for (&peer, friend) in &self.friends.book.contacts {
                let response = ui
                    .selectable_label(
                        self.friends.selected == Some(peer),
                        if self.friends.unread.contains(&peer) {
                            format!("● {}", friend.nick)
                        } else {
                            friend.nick.clone()
                        },
                    )
                    .on_hover_text(peer.to_string());
                if response.clicked()
                    && !self.friends.message_pending
                    && self.friends.selected != Some(peer)
                {
                    self.friends.selected = Some(peer);
                    self.friends.draft.clear();
                    self.friends.pending_id = None;
                }
            }
        });
    }

    fn friend_conversation(&mut self, ui: &mut egui::Ui, peer: EndpointId) {
        let Some(friend) = self.friends.book.contacts.get(&peer).cloned() else {
            return;
        };
        ui.separator();
        ui.heading(&friend.nick);
        egui::ScrollArea::vertical()
            .id_salt(("dm", peer))
            .max_height(210.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let messages = self
                    .friends
                    .book
                    .messages
                    .get(&peer)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                if messages.is_empty() {
                    ui.weak("Nenhuma mensagem direta.");
                }
                for message in messages {
                    ui.strong(if message.outgoing {
                        "Você"
                    } else {
                        &friend.nick
                    });
                    ui.label(&message.text);
                }
            });
        ui.horizontal(|ui| {
            let input = ui.add_enabled(
                !self.friends.message_pending,
                egui::TextEdit::singleline(&mut self.friends.draft)
                    .hint_text("Mensagem direta")
                    .char_limit(1500),
            );
            let enter = input.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui
                .add_enabled(!self.friends.message_pending, egui::Button::new("Enviar"))
                .clicked()
                || enter
            {
                self.send_dm(ui.ctx(), friend.clone());
            }
            if self.friends.message_pending {
                ui.spinner();
            }
        });
        if ui
            .add_enabled(
                self.friends.endpoint.is_some() && !self.friends.picking,
                egui::Button::new("Escolher arquivo…"),
            )
            .clicked()
        {
            self.friends.picking = true;
            self.submit(ui.ctx(), async move {
                Event::FriendFilePicked(
                    None,
                    peer,
                    avatar::choose_file("Enviar arquivo ao amigo", false).await,
                )
            });
        }
    }

    fn send_dm(&mut self, ctx: &egui::Context, friend: Contact) {
        if self.friends.message_pending {
            return;
        }
        let Some(endpoint) = self.friends.endpoint.clone() else {
            return;
        };
        let Some(text) = direct::message_text(&self.friends.draft) else {
            return;
        };
        let peer = friend.address.id;
        let id = self
            .friends
            .pending_id
            .as_ref()
            .filter(|(id, previous, _)| *id == peer && previous == &text)
            .map_or_else(Uuid::new_v4, |(_, _, id)| *id);
        self.friends.pending_id = Some((peer, text.clone(), id));
        self.friends.message_pending = true;
        self.submit(ctx, async move {
            let result = direct::send_message(endpoint, friend.address, id, text.clone()).await;
            Event::FriendMessageSent(peer, id, text, result)
        });
    }

    pub(super) fn finish_dm(
        &mut self,
        peer: EndpointId,
        id: Uuid,
        text: String,
        result: Result<()>,
    ) {
        self.friends.message_pending = false;
        match result.and_then(|()| {
            self.friends.store_message(
                peer,
                Message {
                    id,
                    text,
                    outgoing: true,
                },
            )
        }) {
            Ok(()) => {
                self.friends.draft.clear();
                self.friends.pending_id = None;
                self.friends.error = None;
            }
            Err(error) => {
                self.friends.error = Some(format!(
                    "Falha ao enviar mensagem · {error:#}. Tente novamente quando o amigo estiver online."
                ))
            }
        }
    }

    pub(super) fn friend_download_dir_picked(
        &mut self,
        room: Option<Uuid>,
        peer: EndpointId,
        id: Uuid,
        selected: Result<Option<PathBuf>>,
    ) {
        self.friends.picking = false;
        match selected {
            Ok(Some(chosen)) => {
                if let Some(Transfer::Incoming { path, .. }) =
                    self.friends.files.get_mut(&(room, peer, id))
                {
                    *path = chosen.to_string_lossy().into_owned();
                }
            }
            Ok(None) => {}
            Err(error) => self.friends.error = Some(error.to_string()),
        }
    }

    pub(super) fn friend_file_picked(
        &mut self,
        ctx: &egui::Context,
        room: Option<Uuid>,
        peer: EndpointId,
        selected: Result<Option<PathBuf>>,
    ) {
        self.friends.picking = false;
        let path = match selected {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(error) => {
                self.friends.error = Some(error.to_string());
                return;
            }
        };
        let Some(endpoint) = self.friends.endpoint.clone() else {
            return;
        };
        let address = match room {
            None => self
                .friends
                .book
                .contacts
                .get(&peer)
                .map(|friend| friend.address.clone()),
            Some(scope) if self.friends.room == Some(scope) => self
                .friends
                .room_peers
                .iter()
                .find(|(_, address)| address.id == peer)
                .map(|(_, address)| address.clone()),
            _ => None,
        };
        let Some(address) = address else {
            return;
        };
        let active = self
            .friends
            .files
            .values()
            .filter(|file| matches!(file, Transfer::Outgoing { .. }))
            .count();
        if active >= direct::MAX_ACTIVE {
            self.friends.error =
                Some("Muitos envios simultâneos. Aguarde um deles terminar.".into());
            return;
        }
        self.friends.prune_files();
        let progress = Progress::default();
        let size = Progress::default();
        let id = Uuid::new_v4();
        let tx = self.tx.clone();
        let task = self.runtime.spawn({
            let progress = progress.clone();
            let size = size.clone();
            let path = path.clone();
            let ctx = ctx.clone();
            async move {
                let result = direct::send_file(endpoint, address, path, progress, size, room).await;
                let _ = tx.send(Event::FriendFileSent(room, peer, id, result));
                ctx.request_repaint();
            }
        });
        self.friends.files.insert(
            (room, peer, id),
            Transfer::Outgoing {
                path,
                size,
                progress,
                since: Instant::now(),
                task: task.abort_handle(),
            },
        );
    }

    pub(super) fn sync_room_files(&mut self, ctx: &egui::Context) {
        if self.rooms.active()
            && self.friends.endpoint.is_none()
            && !self.friends.starting
            && self.friends.error.is_none()
        {
            self.start_friends(ctx);
        }
        let next = self
            .friends
            .endpoint
            .as_ref()
            .and_then(|endpoint| self.rooms.file_peers(endpoint));
        let scope = next.as_ref().map(|(scope, _)| *scope);
        let scope_changed = self.friends.room != scope;
        if scope_changed {
            self.friends.files.retain(|(room, _, _), transfer| {
                if room.is_none() {
                    return true;
                }
                if let Transfer::Outgoing { task, .. } = transfer {
                    task.abort();
                }
                false
            });
            self.friends.room = scope;
            self.friends.room_target = None;
            if scope.is_none() {
                self.friends.room_open = false;
            }
        }
        let peers = next.map_or_else(Vec::new, |(_, peers)| peers);
        if self.friends.room_peers != peers || scope_changed {
            if let Ok(mut trust) = self.friends.room_trust.write() {
                *trust = scope
                    .map(|scope| (scope, peers.iter().map(|(_, address)| address.id).collect()));
            }
            self.friends.room_peers = peers;
        }
    }

    pub(super) fn room_files_button(&mut self, ui: &mut egui::Ui) {
        if ui.button("Arquivos da sala").clicked() {
            self.rooms.close_participants();
            self.start_friends(ui.ctx());
            self.friends.room_open = !self.friends.room_open;
        }
    }

    pub(super) fn room_files_window(&mut self, ctx: &egui::Context) {
        if !self.friends.room_open || !self.rooms.active() {
            return;
        }
        let mut open = true;
        egui::Window::new("Arquivos da sala").open(&mut open).collapsible(false)
            .default_width(490.0).show(ctx, |ui| {
                ui.label("Escolha um participante para enviar um arquivo. O destinatário precisa aceitar.");
                if self.friends.room_peers.is_empty() {
                    ui.weak("Aguardando participantes com suporte a arquivos da sala.");
                }
                ui.horizontal_wrapped(|ui| {
                    for (nick, address) in &self.friends.room_peers {
                        ui.selectable_value(&mut self.friends.room_target, Some(address.id), nick);
                    }
                });
                if let (Some(scope), Some(peer)) = (self.friends.room, self.friends.room_target)
                    && self.friends.room_peers.iter().any(|(_, address)| address.id == peer)
                    && ui.add_enabled(!self.friends.picking, egui::Button::new("Escolher arquivo…")).clicked()
                {
                    self.friends.picking = true;
                    self.submit(ctx, async move {
                        Event::FriendFilePicked(Some(scope), peer, avatar::choose_file("Enviar arquivo na sala", false).await)
                    });
                }
                ui.separator();
                let mut pick_dest = None;
                let picking = self.friends.picking;
                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    for ((room, peer, id), transfer) in &mut self.friends.files {
                        if room.is_none() || *room != self.friends.room { continue; }
                        let name = self.friends.room_peers.iter().find(|(_, address)| address.id == *peer)
                            .map_or("Participante", |(nick, _)| nick.as_str());
                        if let Some(file_name) =
                            ui.push_id(id, |ui| transfer_card(ui, name, transfer, picking)).inner
                        {
                            pick_dest = Some((*room, *peer, *id, file_name));
                        }
                    }
                });
                if let Some((room, peer, id, file_name)) = pick_dest {
                    self.friends.picking = true;
                    self.submit(ctx, async move {
                        Event::FriendDownloadDirPicked(
                            room,
                            peer,
                            id,
                            avatar::choose_save_path("Escolher pasta de destino", file_name).await,
                        )
                    });
                }
                if let Some(error) = &self.friends.error { ui.colored_label(ui.visuals().error_fg_color, error); }
            });
        self.friends.room_open = open;
    }

    fn friend_transfers(&mut self, ui: &mut egui::Ui) {
        if self.friends.files.is_empty() {
            return;
        }
        ui.separator();
        ui.heading("Transferências");
        let mut pick_dest = None;
        let picking = self.friends.picking;
        for ((room, peer, id), file) in &mut self.friends.files {
            if room.is_some() {
                continue;
            }
            let name = self
                .friends
                .book
                .contacts
                .get(peer)
                .map_or("Amigo", |person| person.nick.as_str());
            if let Some(file_name) =
                ui.push_id(id, |ui| transfer_card(ui, name, file, picking)).inner
            {
                pick_dest = Some((*room, *peer, *id, file_name));
            }
        }
        if let Some((room, peer, id, file_name)) = pick_dest {
            self.friends.picking = true;
            self.submit(ui.ctx(), async move {
                Event::FriendDownloadDirPicked(
                    room,
                    peer,
                    id,
                    avatar::choose_save_path("Escolher pasta de destino", file_name).await,
                )
            });
        }
    }
}

fn transfer_card(
    ui: &mut egui::Ui,
    peer: &str,
    file: &mut Transfer,
    picking: bool,
) -> Option<String> {
    let mut cancelled = false;
    let mut pick_file_name = None;
    ui.group(|ui| match file {
        Transfer::Incoming {
            name,
            bytes,
            path,
            choice,
            cancel,
            progress,
            since,
        } => {
            ui.strong(format!("{peer} · {name}"));
            if choice.is_some() {
                ui.label(format!("Oferta de arquivo · {}", format_bytes(*bytes)));
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(path)
                            .hint_text("Caminho completo para salvar"),
                    );
                    if ui
                        .add_enabled(!picking, egui::Button::new("Escolher pasta…"))
                        .clicked()
                    {
                        pick_file_name = Some(name.clone());
                    }
                });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            PathBuf::from(&*path).is_absolute(),
                            egui::Button::new("Aceitar"),
                        )
                        .clicked()
                    {
                        if let Some(reply) = choice.take() {
                            let _ = reply.send(Some(PathBuf::from(&*path)));
                            *since = Instant::now();
                        }
                    }
                    if ui.button("Recusar").clicked()
                        && let Some(reply) = choice.take()
                    {
                        let _ = reply.send(None);
                    }
                });
            } else {
                progress_ui(ui, progress, *bytes, *since);
                if ui.button("Cancelar").clicked()
                    && let Some(cancel) = cancel.take()
                {
                    let _ = cancel.send(());
                }
            }
        }
        Transfer::Outgoing {
            path,
            size,
            progress,
            since,
            task,
        } => {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Arquivo");
            ui.strong(format!("Para {peer} · {file_name}"));
            if progress.load(Ordering::Relaxed) == 0 {
                ui.weak("Conectando ou aguardando aceite");
            }
            progress_ui(ui, progress, size.load(Ordering::Relaxed), *since);
            if ui.button("Cancelar").clicked() {
                task.abort();
                cancelled = true;
            }
        }
        Transfer::Done(message) => {
            ui.label(message.as_str());
        }
        Transfer::Failed(message) => {
            ui.label(RichText::new(message.as_str()).color(ui.visuals().error_fg_color));
        }
    });
    if cancelled {
        *file = Transfer::Failed("Envio cancelado.".into());
    }
    pick_file_name
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_progress_pair(done: u64, total: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let t = total as f64;
    let d = done as f64;
    if t >= GIB {
        format!("{:.2} / {:.2} GB", d / GIB, t / GIB)
    } else if t >= MIB {
        format!("{:.1} / {:.1} MB", d / MIB, t / MIB)
    } else if t >= KIB {
        format!("{:.1} / {:.1} KB", d / KIB, t / KIB)
    } else {
        format!("{done} / {total} B")
    }
}

fn format_rate(bytes_per_sec: f64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes_per_sec >= MIB {
        format!("{:.2} MB/s", bytes_per_sec / MIB)
    } else if bytes_per_sec >= KIB {
        format!("{:.1} KB/s", bytes_per_sec / KIB)
    } else {
        format!("{bytes_per_sec:.0} B/s")
    }
}

fn progress_ui(ui: &mut egui::Ui, progress: &Progress, size: u64, since: Instant) {
    let bytes = progress.load(Ordering::Relaxed);
    let bytes_per_sec = bytes as f64 / since.elapsed().as_secs_f64().max(0.01);
    let fraction = if size == 0 {
        0.0
    } else {
        bytes as f32 / size as f32
    };
    ui.add(egui::ProgressBar::new(fraction).text(format!(
        "{} · {}",
        format_progress_pair(bytes, size),
        format_rate(bytes_per_sec)
    )));
    ui.ctx().request_repaint_after(Duration::from_millis(200));
}

fn download_path(name: &str) -> String {
    #[cfg(windows)]
    const HOME_VAR: &str = "USERPROFILE";
    #[cfg(not(windows))]
    const HOME_VAR: &str = "HOME";
    std::env::var_os(HOME_VAR)
        .map(PathBuf::from)
        .map(|home| home.join("Downloads"))
        .filter(|dir| dir.is_dir())
        .map_or_else(String::new, |dir| {
            dir.join(name).to_string_lossy().into_owned()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_file_sizes_and_transfer_rates_in_gb_mb_and_mb_s() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(15 * 1024 * 1024), "15.0 MB");
        assert_eq!(format_bytes(4_066_887_894), "3.79 GB");
        assert_eq!(
            format_progress_pair(3_833_462_784, 4_066_887_894),
            "3.57 / 3.79 GB"
        );
        assert_eq!(
            format_progress_pair(5 * 1024 * 1024, 10 * 1024 * 1024),
            "5.0 / 10.0 MB"
        );
        assert_eq!(format_rate(26_423.1 * 1024.0), "25.80 MB/s");
        assert_eq!(format_rate(512.0 * 1024.0), "512.0 KB/s");
    }
}
