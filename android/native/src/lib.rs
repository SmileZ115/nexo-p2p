#[allow(dead_code)]
#[path = "../../../src/profile.rs"]
mod profile;
#[allow(dead_code)]
#[path = "../../../src/room.rs"]
mod room;
#[path = "../../../src/signal.rs"]
mod signal;

mod diagnostics {
    #[derive(Clone)]
    pub struct Diagnostics;

    impl Diagnostics {
        pub fn info(&self, event: &'static str, detail: impl std::fmt::Display) {
            self.write(4, event, detail);
        }

        pub fn warn(&self, event: &'static str, detail: impl std::fmt::Display) {
            self.write(5, event, detail);
        }

        fn write(&self, priority: i32, event: &str, detail: impl std::fmt::Display) {
            #[cfg(target_os = "android")]
            {
                use std::ffi::{CString, c_char, c_int};
                #[link(name = "log")]
                unsafe extern "C" {
                    fn __android_log_write(
                        priority: c_int,
                        tag: *const c_char,
                        text: *const c_char,
                    ) -> c_int;
                }
                if let Ok(text) = CString::new(format!("[{event}] {detail}")) {
                    // The terminating NUL and pointers remain valid during this synchronous call.
                    unsafe {
                        __android_log_write(priority, c"Janjinha".as_ptr(), text.as_ptr());
                    }
                }
            }
            #[cfg(not(target_os = "android"))]
            eprintln!("{priority} [{event}] {detail}");
        }
    }
}

use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, ensure};
use jni::{
    JNIEnv,
    objects::{JClass, JString},
    sys::jstring,
};
use profile::{ProfileImages, RoomProfile};
use room::{LiveStream, PeerMessage, Room, RoomEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use signal::{Kind, Signal};
use tokio::{runtime::Runtime, sync::oneshot, task::AbortHandle};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum Command {
    Open {
        nick: String,
        invite: Option<String>,
    },
    Close,
    Poll,
    Watch {
        peer: Uuid,
        stream: Uuid,
        request: Uuid,
    },
    Unwatch {
        peer: Uuid,
        stream: Uuid,
        request: Uuid,
    },
    Description {
        peer: Uuid,
        stream: Uuid,
        request: Uuid,
        id: Uuid,
        kind: Kind,
        sdp: String,
        lan: bool,
    },
    Failed {
        peer: Uuid,
        stream: Uuid,
        request: Uuid,
    },
    Publish {
        stream: Option<LiveStream>,
    },
    Invite,
}

struct Opening {
    abort: AbortHandle,
    result: oneshot::Receiver<Result<Room>>,
}

struct Client {
    runtime: Runtime,
    opening: Option<Opening>,
    room: Option<Room>,
    nick: String,
    stream: Option<LiveStream>,
}

impl Client {
    fn new() -> Result<Self> {
        Ok(Self {
            runtime: tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .thread_name("janjinha-room")
                .build()?,
            opening: None,
            room: None,
            nick: String::new(),
            stream: None,
        })
    }

    fn close(&mut self) {
        self.stream = None;
        if let Some(opening) = self.opening.take() {
            opening.abort.abort();
        }
        if let Some(room) = self.room.take() {
            self.runtime.spawn(room.close());
        }
    }

    fn route(&self, peer: Uuid, message: PeerMessage) -> Result<()> {
        self.room
            .as_ref()
            .context("Entre em uma sala primeiro.")?
            .route(peer, message)
    }

    fn call(&mut self, command: Command) -> Result<Value> {
        match command {
            Command::Open { nick, invite } => {
                let nick = signal::nickname(&nick).context("Informe um nick.")?;
                self.close();
                self.nick.clone_from(&nick);
                let (sender, result) = oneshot::channel();
                let task = self.runtime.spawn(async move {
                    let result = match invite {
                        Some(invite) => {
                            Room::join(
                                invite.trim().to_owned(),
                                nick,
                                false,
                                diagnostics::Diagnostics,
                            )
                            .await
                        }
                        None => {
                            Room::create(String::new(), nick, false, diagnostics::Diagnostics).await
                        }
                    };
                    let _ = sender.send(result);
                });
                self.opening = Some(Opening {
                    abort: task.abort_handle(),
                    result,
                });
            }
            Command::Close => self.close(),
            Command::Poll => return self.poll(),
            Command::Watch {
                peer,
                stream,
                request,
            } => self.route(peer, PeerMessage::Watch { stream, request })?,
            Command::Unwatch {
                peer,
                stream,
                request,
            } => self.route(peer, PeerMessage::Unwatch { stream, request })?,
            Command::Failed {
                peer,
                stream,
                request,
            } => self.route(
                peer,
                PeerMessage::Failed {
                    stream,
                    request,
                    message: "O Janjinha Android não conseguiu abrir a mídia.".into(),
                },
            )?,
            Command::Description {
                peer,
                stream,
                request,
                id,
                kind,
                sdp,
                lan,
            } => {
                ensure!(
                    sdp.len() <= 60_000
                        && sdp.starts_with("v=0")
                        && sdp.lines().any(|line| line.starts_with("a=candidate:")),
                    "O WebRTC não encontrou uma rota de mídia."
                );
                let code = Signal {
                    kind,
                    id,
                    sdp,
                    lan,
                    nick: Some(self.nick.clone()),
                    title: None,
                };
                let message = match code.kind {
                    Kind::Offer => PeerMessage::Offer {
                        stream,
                        request,
                        code: code.encode()?,
                    },
                    Kind::Answer => PeerMessage::Answer {
                        stream,
                        request,
                        code: code.encode()?,
                    },
                };
                self.route(peer, message)?;
            }
            Command::Publish { stream } => {
                self.room.as_ref().context("Entre em uma sala primeiro.")?;
                self.stream = stream;
            }
            Command::Invite => {
                let room = self.room.as_ref().context("Entre em uma sala primeiro.")?;
                return Ok(json!({ "invite": room.invite_link()? }));
            }
        }
        Ok(json!({}))
    }

    fn poll(&mut self) -> Result<Value> {
        let mut events = Vec::new();
        if let Some(opening) = &mut self.opening {
            match opening.result.try_recv() {
                Ok(result) => {
                    self.opening = None;
                    let room = result?;
                    events.push(json!({ "type": "opened", "id": room.id, "title": room.title, "lan": room.is_lan() }));
                    self.room = Some(room);
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.opening = None;
                    anyhow::bail!("A tentativa de conectar à sala terminou.");
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if let Some(room) = &mut self.room {
            room.publish(
                self.stream.clone().into_iter().collect(),
                &self.nick,
                &RoomProfile::default(),
                &ProfileImages::default(),
            );
            for _ in 0..48 {
                let Some(event) = room.event() else { break };
                match event {
                    RoomEvent::Peer {
                        from,
                        message:
                            PeerMessage::Offer {
                                stream,
                                request,
                                code,
                            },
                    } => {
                        events.push(description_event(
                            "offer",
                            from,
                            stream,
                            request,
                            &code,
                            Kind::Offer,
                        ));
                    }
                    RoomEvent::Peer {
                        from,
                        message:
                            PeerMessage::Answer {
                                stream,
                                request,
                                code,
                            },
                    } => {
                        events.push(description_event(
                            "answer",
                            from,
                            stream,
                            request,
                            &code,
                            Kind::Answer,
                        ));
                    }
                    RoomEvent::Peer { from, message } => {
                        events.push(json!({ "type": "peer", "from": from, "message": message }));
                    }
                    RoomEvent::State { members } => {
                        events.push(json!({ "type": "state", "members": members }));
                    }
                    _ => {}
                }
            }
            if room.disconnected() {
                self.close();
                events.push(json!({ "type": "disconnected" }));
            }
        }
        Ok(json!({ "events": events }))
    }
}

fn description_event(
    label: &str,
    from: Uuid,
    stream: Uuid,
    request: Uuid,
    code: &str,
    kind: Kind,
) -> Value {
    match Signal::decode(code, kind) {
        Ok(signal) => json!({
            "type": label, "from": from, "stream": stream, "request": request,
            "id": signal.id, "lan": signal.lan, "sdp": signal.sdp
        }),
        Err(_) => json!({
            "type": "peer", "from": from,
            "message": { "type": "failed", "stream": stream, "request": request, "message": "Descrição de mídia inválida." }
        }),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_io_github_smilez115_janjinha_RoomNative_exchange(
    mut env: JNIEnv,
    _: JClass,
    command: JString,
) -> jstring {
    static CLIENT: OnceLock<Mutex<Option<Client>>> = OnceLock::new();
    let reply = (|| -> Result<Value> {
        let command: String = env.get_string(&command)?.into();
        let command = serde_json::from_str(&command)?;
        let mut client = CLIENT
            .get_or_init(|| Mutex::new(None))
            .lock()
            .map_err(|_| anyhow::anyhow!("Sinalização indisponível."))?;
        if client.is_none() {
            *client = Some(Client::new()?);
        }
        client
            .as_mut()
            .context("Sinalização indisponível.")?
            .call(command)
    })()
    .unwrap_or_else(|error| json!({ "error": error.to_string() }));
    env.new_string(reply.to_string())
        .map_or(std::ptr::null_mut(), JString::into_raw)
}
