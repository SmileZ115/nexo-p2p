use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use url::Url;
use uuid::Uuid;

pub const RATES: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
const MAX_POSITION: f64 = 86_400.0;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum Source {
    Youtube(String),
    Direct(String),
}

impl Source {
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        ensure!(input.len() <= 2048, "O endereço de vídeo é longo demais.");
        let url = Url::parse(input).context("Informe um endereço HTTPS de vídeo.")?;
        ensure!(
            url.scheme() == "https" && url.username().is_empty() && url.password().is_none(),
            "Use um link HTTPS sem credenciais no endereço."
        );
        let host = url
            .domain()
            .context("Informe um endereço HTTPS de vídeo.")?;
        match host {
            "youtu.be" | "youtube.com" | "www.youtube.com" | "m.youtube.com"
            | "music.youtube.com" => {
                let mut segments = url.path_segments().into_iter().flatten();
                let first = segments.next().unwrap_or("");
                let id = match (host, first) {
                    ("youtu.be", id) => Some(id.to_owned()),
                    (_, "watch") => url
                        .query_pairs()
                        .find(|(name, _)| name == "v")
                        .map(|(_, id)| id.into_owned()),
                    (_, "shorts" | "embed" | "live") => segments.next().map(str::to_owned),
                    _ => None,
                }
                .context("Informe o link de um vídeo individual do YouTube.")?;
                ensure!(
                    id.len() == 11
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                    "Identificador do YouTube inválido."
                );
                Ok(Self::Youtube(id))
            }
            _ => {
                ensure!(
                    host.contains('.')
                        && !host.ends_with(".localhost")
                        && !host.ends_with(".local"),
                    "Use um endereço de vídeo acessível aos participantes."
                );
                Ok(Self::Direct(url.into()))
            }
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub source: Source,
    pub position: f64,
    pub rate: f64,
    pub playing: bool,
    pub controls: bool,
    pub blocked: Vec<Uuid>,
}

impl Snapshot {
    pub fn can_control(&self, member: Uuid, owner: bool) -> bool {
        owner || (self.controls && !self.blocked.contains(&member))
    }

    pub fn elapsed(&self, seconds: f64) -> f64 {
        (self.position
            + if self.playing {
                seconds * self.rate
            } else {
                0.0
            })
        .min(MAX_POSITION)
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Load {
        url: String,
        #[serde(default = "controls_enabled")]
        controls: bool,
    },
    Close {
        id: Uuid,
    },
    Play {
        id: Uuid,
        playing: bool,
    },
    Seek {
        id: Uuid,
        seconds: f64,
    },
    Rate {
        id: Uuid,
        rate: f64,
    },
    Controls {
        id: Uuid,
        enabled: bool,
    },
    Block {
        id: Uuid,
        member: Uuid,
        blocked: bool,
    },
}

fn controls_enabled() -> bool {
    true
}

pub struct Playback {
    state: Snapshot,
    updated: Instant,
}

impl Playback {
    pub fn new(source: Source, controls: bool) -> Self {
        Self {
            state: Snapshot {
                id: Uuid::new_v4(),
                source,
                position: 0.0,
                rate: 1.0,
                playing: false,
                controls,
                blocked: Vec::new(),
            },
            updated: Instant::now(),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.state.clone();
        snapshot.position = snapshot.elapsed(self.updated.elapsed().as_secs_f64());
        snapshot
    }

    pub fn apply(&mut self, sender: Uuid, owner: bool, action: Action) -> bool {
        let id = match &action {
            Action::Play { id, .. }
            | Action::Seek { id, .. }
            | Action::Rate { id, .. }
            | Action::Controls { id, .. }
            | Action::Block { id, .. } => *id,
            Action::Load { .. } | Action::Close { .. } => return false,
        };
        if id != self.state.id || !self.state.can_control(sender, owner) {
            return false;
        }
        let mut state = self.snapshot();
        match action {
            Action::Play { playing, .. } => state.playing = playing,
            Action::Seek { seconds, .. } if (0.0..=MAX_POSITION).contains(&seconds) => {
                state.position = seconds
            }
            Action::Rate { rate, .. } if RATES.contains(&rate) => state.rate = rate,
            Action::Controls { enabled, .. } if owner => state.controls = enabled,
            Action::Block {
                member, blocked, ..
            } if owner => {
                state.blocked.retain(|id| *id != member);
                if blocked {
                    state.blocked.push(member);
                }
            }
            _ => return false,
        }
        self.state = state;
        self.updated = Instant::now();
        true
    }

    pub fn remove_member(&mut self, id: Uuid) {
        self.state.blocked.retain(|blocked| *blocked != id);
    }
}
