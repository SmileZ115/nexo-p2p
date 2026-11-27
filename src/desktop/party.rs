use std::{
    net::{Ipv4Addr, TcpListener},
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use axum::{Json, Router, extract::State, http::header, response::Html, routing::get};
use eframe::egui;
use tokio::{runtime::Handle, task::JoinHandle};
use uuid::Uuid;

use crate::{
    room::Room,
    shared_video::{Action, RATES, Snapshot, Source},
};

use super::native_player::{NativePlayer, choose_file};

type LocalState = Arc<Mutex<Option<(Snapshot, Instant)>>>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Service {
    #[default]
    Youtube,
    YoutubeMusic,
    Spotify,
    Direct,
    File,
}

struct NativeSlot {
    room_id: Option<Uuid>,
    label: String,
    player: NativePlayer,
}

#[derive(Default)]
pub(super) struct Party {
    shared: LocalState,
    open: bool,
    url: String,
    seek: String,
    error: Option<String>,
    player: Option<Player>,
    native: Option<NativeSlot>,
    file: Option<mpsc::Receiver<Result<Option<PathBuf>>>>,
    service: Service,
    music: bool,
    shared_controls: bool,
    local_volume: Option<f64>,
    local_muted: bool,
}

impl Party {
    pub fn update(&mut self, video: Option<Snapshot>) {
        *self.shared.lock().unwrap() = video.map(|video| (video, Instant::now()));
    }

    pub fn close_room(&mut self) {
        self.update(None);
        self.player = None;
        if self
            .native
            .as_ref()
            .is_some_and(|media| media.room_id.is_some())
        {
            self.native = None;
        }
    }

    pub fn open(&self) -> bool {
        self.open
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn show(&mut self, ctx: &egui::Context, room: Option<&Room>, runtime: &Handle) {
        let snapshot = current(&self.shared);
        if let Some(result) = self
            .file
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok())
        {
            self.file = None;
            self.error = result
                .and_then(|path| {
                    if let Some(path) = path {
                        let mut player = NativePlayer::from_file(&path)?;
                        player.play(true)?;
                        self.native = Some(NativeSlot {
                            room_id: None,
                            label: path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                            player,
                        });
                    }
                    Ok(())
                })
                .err()
                .map(|error| error.to_string());
        }
        if let Some(native) = &mut self.native {
            let result = match native.room_id {
                Some(id) => match snapshot.as_ref().filter(|state| state.id == id) {
                    Some(state) => native
                        .player
                        .poll(ctx)
                        .and_then(|_| native.player.sync(state)),
                    None => {
                        self.native = None;
                        Ok(())
                    }
                },
                None => native.player.poll(ctx),
            };
            if let Err(error) = result {
                self.native = None;
                self.error = Some(error.to_string());
            }
        }
        if !self.open {
            return;
        }
        let mut open = self.open;
        egui::Window::new("Mídia")
            .open(&mut open)
            .default_width(430.0)
            .collapsible(false)
            .show(ctx, |ui| {
                self.source_form(ui, room, runtime, snapshot.is_some());
                if let (Some(room), Some(video)) = (room, snapshot.as_ref()) {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.heading("Reprodução da sala");
                        match &video.source {
                            Source::Direct(uri) => {
                                if ui.button("Assistir no Janjinha").clicked() {
                                    self.error = NativePlayer::open(uri)
                                        .map(|player| {
                                            self.native = Some(NativeSlot {
                                                room_id: Some(video.id),
                                                label: "Mídia da sala".into(),
                                                player,
                                            });
                                        })
                                        .err()
                                        .map(|error| error.to_string());
                                }
                                if ui.small_button("Abrir no navegador").clicked() {
                                    self.open_external(runtime);
                                }
                            }
                            Source::Youtube(_) => {
                                if ui.button("Abrir player oficial").clicked() {
                                    self.open_external(runtime);
                                }
                            }
                        }
                    });
                    self.controls(ui, room, video);
                }
                let mut close_player = false;
                if let Some(native) = &mut self.native {
                    ui.separator();
                    ui.label(&native.label);
                    native.player.show(ui);
                    if native.player.playing() {
                        ctx.request_repaint_after(Duration::from_millis(33));
                    }
                    ui.horizontal_wrapped(|ui| {
                        if native.room_id.is_none()
                            && !native.player.ended
                            && ui
                                .button(if native.player.playing() {
                                    "Pausar"
                                } else {
                                    "Reproduzir"
                                })
                                .clicked()
                        {
                            self.error = native
                                .player
                                .play(!native.player.playing())
                                .err()
                                .map(|error| error.to_string());
                        }
                        if let Some(position) = native.player.position() {
                            let position = position as u64;
                            ui.label(format!("{:02}:{:02}", position / 60, position % 60));
                        }
                        if native.player.ended {
                            ui.weak("Reprodução concluída");
                        }
                        let volume = self.local_volume.get_or_insert(0.7);
                        ui.add(egui::Slider::new(volume, 0.0..=1.0).text("Volume local"));
                        ui.checkbox(&mut self.local_muted, "Mudo");
                        close_player = ui.button("Fechar player local").clicked();
                    });
                }
                if close_player {
                    self.native = None;
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        self.open = open;
        if let Some(native) = &self.native {
            native
                .player
                .volume(self.local_volume.unwrap_or(0.7), self.local_muted);
        }
    }

    fn source_form(
        &mut self,
        ui: &mut egui::Ui,
        room: Option<&Room>,
        runtime: &Handle,
        has_video: bool,
    ) {
        ui.horizontal(|ui| {
            if ui
                .selectable_value(&mut self.music, false, "Vídeo")
                .changed()
            {
                self.service = Service::Youtube;
            }
            if ui
                .selectable_value(&mut self.music, true, "Música")
                .changed()
            {
                self.service = Service::YoutubeMusic;
            }
        });
        ui.horizontal_wrapped(|ui| {
            if self.music {
                ui.selectable_value(&mut self.service, Service::YoutubeMusic, "YouTube Music");
                ui.selectable_value(&mut self.service, Service::Spotify, "Spotify");
            } else {
                ui.selectable_value(&mut self.service, Service::Youtube, "YouTube");
            }
            ui.selectable_value(&mut self.service, Service::Direct, "Link direto");
            ui.selectable_value(&mut self.service, Service::File, "Arquivo");
        });
        if self.service == Service::File {
            if ui
                .add_enabled(self.file.is_none(), egui::Button::new("Escolher arquivo…"))
                .clicked()
            {
                let (tx, rx) = mpsc::channel();
                let ctx = ui.ctx().clone();
                runtime.spawn(async move {
                    let _ = tx.send(choose_file().await);
                    ctx.request_repaint();
                });
                self.file = Some(rx);
            }
            ui.weak("O arquivo toca somente neste computador.");
            return;
        }
        let share = room.is_some_and(|room| room.creator) && self.service != Service::Spotify;
        if share {
            ui.label("Quem pode controlar?");
            ui.radio_value(&mut self.shared_controls, false, "Somente eu");
            ui.radio_value(&mut self.shared_controls, true, "Todos na sala");
        }
        let button = if share {
            if has_video {
                "Substituir na sala"
            } else {
                "Adicionar à sala"
            }
        } else {
            "Abrir para mim"
        };
        if self.service == Service::Spotify {
            ui.weak("Abre no Spotify. As contas e os controles são individuais.");
        } else if matches!(self.service, Service::Youtube | Service::YoutubeMusic) {
            ui.weak("Usa o player oficial em uma aba.");
        }
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.url)
                    .hint_text("Cole o link")
                    .char_limit(2048),
            );
            if ui.button(button).clicked() {
                self.error = self
                    .load(room.filter(|_| share))
                    .err()
                    .map(|error| error.to_string());
                if self.error.is_none() {
                    self.url.clear();
                }
            }
        });
    }

    fn load(&mut self, room: Option<&Room>) -> Result<()> {
        let url = self.url.trim();
        if self.service == Service::Spotify {
            let url = url::Url::parse(url).context("Informe um link do Spotify.")?;
            anyhow::ensure!(
                url.scheme() == "https"
                    && url.host_str() == Some("open.spotify.com")
                    && url.username().is_empty()
                    && url.password().is_none(),
                "Informe um link de open.spotify.com."
            );
            super::open_url(url.as_str())?;
            return Ok(());
        }
        let source = Source::parse(url)?;
        match (&source, self.service) {
            (Source::Youtube(_), Service::Youtube | Service::YoutubeMusic)
            | (Source::Direct(_), Service::Direct) => {}
            _ => anyhow::bail!("O link não corresponde à fonte selecionada."),
        }
        if let Some(room) = room {
            return room.video(Action::Load {
                url: url.into(),
                controls: self.shared_controls,
            });
        }
        match source {
            Source::Youtube(_) => super::open_url(url)?,
            Source::Direct(uri) => {
                let mut player = NativePlayer::open(&uri)?;
                player.play(true)?;
                self.native = Some(NativeSlot {
                    room_id: None,
                    label: "Link direto".into(),
                    player,
                });
            }
        }
        Ok(())
    }

    fn open_external(&mut self, runtime: &Handle) {
        self.error = self
            .open_player(runtime)
            .err()
            .map(|error| error.to_string());
    }

    fn controls(&mut self, ui: &mut egui::Ui, room: &Room, video: &Snapshot) {
        let id = video.id;
        let sec = video.position as u64;
        ui.label(format!(
            "{} · {:02}:{:02} · {}×",
            if video.playing {
                "Reproduzindo"
            } else {
                "Pausado"
            },
            sec / 60,
            sec % 60,
            video.rate
        ));
        let mut action = None;
        ui.add_enabled_ui(video.can_control(room.id, room.creator), |ui| {
            ui.horizontal(|ui| {
                if ui
                    .button(if video.playing {
                        "Pausar"
                    } else {
                        "Reproduzir"
                    })
                    .clicked()
                {
                    action = Some(Action::Play {
                        id,
                        playing: !video.playing,
                    });
                }
                egui::ComboBox::from_id_salt("shared-rate")
                    .selected_text(format!("{}×", video.rate))
                    .show_ui(ui, |ui| {
                        for rate in RATES {
                            if ui
                                .selectable_label(rate == video.rate, format!("{rate}×"))
                                .clicked()
                            {
                                action = Some(Action::Rate { id, rate });
                            }
                        }
                    });
                ui.add(
                    egui::TextEdit::singleline(&mut self.seek)
                        .hint_text("mm:ss")
                        .desired_width(65.0)
                        .char_limit(10),
                );
                if ui.button("Ir para").clicked() {
                    if let Some(seconds) = parse_seek(&self.seek) {
                        action = Some(Action::Seek { id, seconds });
                        self.seek.clear();
                    } else {
                        self.error =
                            Some("Informe minutos e segundos (mm:ss) ou só segundos.".into());
                    }
                }
            });
        });
        if room.creator {
            let mut enabled = video.controls;
            if ui
                .checkbox(&mut enabled, "Participantes podem controlar")
                .changed()
            {
                action = Some(Action::Controls { id, enabled });
            }
            ui.collapsing("Permissões por participante", |ui| {
                for member in room.members.iter().filter(|member| member.id != room.id) {
                    ui.push_id(member.id, |ui| {
                        let mut allowed = !video.blocked.contains(&member.id);
                        if ui.checkbox(&mut allowed, &member.nick).changed() {
                            action = Some(Action::Block {
                                id,
                                member: member.id,
                                blocked: !allowed,
                            });
                        }
                    });
                }
            });
            if ui.button("Encerrar vídeo para todos").clicked() {
                action = Some(Action::Close { id });
            }
        }
        if let Some(action) = action {
            self.error = room.video(action).err().map(|error| error.to_string());
        }
    }

    fn open_player(&mut self, runtime: &Handle) -> Result<()> {
        if self.player.is_none() {
            self.player = Some(Player::start(runtime, self.shared.clone())?);
        }
        super::open_url(&self.player.as_ref().unwrap().url)
            .context("Não foi possível abrir o player no navegador.")
    }
}

impl Drop for Party {
    fn drop(&mut self) {
        *self.shared.lock().unwrap() = None;
    }
}

fn parse_seek(input: &str) -> Option<f64> {
    let input = input.trim();
    let seconds = if let Some((min, sec)) = input.split_once(':') {
        let min = min.parse::<u32>().ok()?;
        let sec = sec.parse::<u32>().ok()?;
        if sec >= 60 {
            return None;
        }
        f64::from(min) * 60.0 + f64::from(sec)
    } else {
        input.parse().ok()?
    };
    (0.0..=86_400.0).contains(&seconds).then_some(seconds)
}

fn current(shared: &LocalState) -> Option<Snapshot> {
    shared.lock().unwrap().as_ref().map(|(video, since)| {
        let mut video = video.clone();
        video.position = video.elapsed(since.elapsed().as_secs_f64());
        video
    })
}

struct Player {
    url: String,
    task: JoinHandle<()>,
}

impl Player {
    fn start(runtime: &Handle, state: LocalState) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let path = format!("/{}", Uuid::new_v4().simple());
        let app = Router::new()
            .route(&format!("{path}/"), get(|| async {
                ([
                    (header::CACHE_CONTROL, "no-store"),
                    (header::REFERRER_POLICY, "strict-origin-when-cross-origin"),
                    (header::CONTENT_SECURITY_POLICY, "default-src 'none'; style-src 'unsafe-inline'; script-src 'self' https://www.youtube.com https://s.ytimg.com; connect-src 'self'; frame-src https://www.youtube.com; media-src https:; frame-ancestors 'none'; base-uri 'none'"),
                ], Html(include_str!("../../ui/party.html")))
            }))
            .route(&format!("{path}/player.js"), get(|| async {
                ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], include_str!("../../ui/party.js"))
            }))
            .route(&format!("{path}/state"), get(|State(state): State<LocalState>| async move {
                ([(header::CACHE_CONTROL, "no-store")], Json(current(&state)))
            })).with_state(state);
        let task = runtime.spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            url: format!("http://{address}{path}/"),
            task,
        })
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
#[tokio::test]
async fn player_serves_room_state_only_at_its_private_loopback_address() -> Result<()> {
    let video = Snapshot {
        id: Uuid::new_v4(),
        source: Source::parse("https://youtu.be/dQw4w9WgXcQ")?,
        position: 15.0,
        rate: 1.25,
        playing: false,
        controls: false,
        blocked: Vec::new(),
    };
    let local = Arc::new(Mutex::new(Some((video.clone(), Instant::now()))));
    let player = Player::start(&Handle::current(), local)?;
    assert!(player.url.starts_with("http://127.0.0.1:"));
    let url = player.url.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(3)))
            .build();
        let agent: ureq::Agent = config.into();
        let body = agent
            .get(format!("{url}state"))
            .call()?
            .body_mut()
            .read_to_string()?;
        let observed: Snapshot = serde_json::from_str(&body)?;
        assert_eq!(observed.id, video.id);
        assert_eq!(observed.position, video.position);
        assert!(!observed.controls);
        let public = url::Url::parse(&url)?.join("/state")?;
        assert!(matches!(
            agent.get(public.as_str()).call(),
            Err(ureq::Error::StatusCode(404))
        ));
        Ok(())
    })
    .await??;
    Ok(())
}
