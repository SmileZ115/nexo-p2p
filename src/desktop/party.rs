use std::{
    net::{Ipv4Addr, TcpListener},
    sync::{Arc, Mutex},
    time::Instant,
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

type LocalState = Arc<Mutex<Option<(Snapshot, Instant)>>>;

#[derive(Default)]
pub(super) struct Party {
    supported: bool,
    shared: LocalState,
    open: bool,
    url: String,
    seek: String,
    error: Option<String>,
    player: Option<Player>,
}

impl Party {
    pub fn update(&mut self, video: Option<Snapshot>, supported: bool) {
        self.supported = supported;
        *self.shared.lock().unwrap() = video.map(|video| (video, Instant::now()));
    }

    pub fn show(&mut self, ui: &mut egui::Ui, room: &Room, runtime: &Handle) {
        let snapshot = current(&self.shared);
        let has_video = snapshot.is_some();
        if !room.creator && (!self.supported || !has_video) {
            return;
        }
        ui.horizontal(|ui| {
            if ui
                .button(if has_video {
                    "Vídeo da sala"
                } else {
                    "Adicionar vídeo"
                })
                .clicked()
            {
                self.open = !self.open;
            }
            if has_video && ui.button("Abrir player").clicked() {
                self.error = self
                    .open_player(runtime)
                    .err()
                    .map(|error| error.to_string());
                self.open |= self.error.is_some();
            }
        });
        let mut open = self.open;
        egui::Window::new("Vídeo da sala")
            .open(&mut open)
            .collapsible(false)
            .show(ui.ctx(), |ui| {
                if room.creator {
                    ui.horizontal(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.url)
                                .hint_text("YouTube ou link HTTPS direto")
                                .char_limit(2048),
                        );
                        if ui
                            .button(if has_video { "Substituir" } else { "Adicionar" })
                            .clicked()
                        {
                            match Source::parse(&self.url).and_then(|_| {
                                room.video(Action::Load {
                                    url: self.url.trim().into(),
                                })
                            }) {
                                Ok(()) => {
                                    self.error = None;
                                    self.url.clear();
                                }
                                Err(error) => self.error = Some(error.to_string()),
                            }
                        }
                    });
                }
                if let Some(video) = &snapshot {
                    self.controls(ui, room, video);
                }
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        self.open = open;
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
