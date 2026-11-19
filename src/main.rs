#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod capture;
mod desktop;
mod diagnostics;
mod display;
mod media;
mod metrics;
mod preferences;
mod preview;
mod quality;
mod signal;
mod viewer;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{Method, StatusCode, header},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::watch};
use uuid::Uuid;

use capture::Capture;
use diagnostics::Diagnostics;
use media::{Broadcast, BroadcastOptions, PRESETS};
use preferences::Preferences;
use quality::Quality;
use signal::{Kind, Signal};

type ApiResult<T> = Result<Json<T>, ApiError>;

struct Options {
    lan: bool,
    test_pattern: bool,
    no_browser: bool,
}

struct Host {
    options: Options,
    origin: String,
    address: String,
    key: String,
    session: Mutex<Session>,
    exit: watch::Sender<bool>,
    log: Diagnostics,
}

#[derive(Default)]
struct Session {
    broadcasts: Vec<Broadcast>,
    error: Option<String>,
    starting: Option<Starting>,
    next_capture: u64,
}

struct Starting {
    id: Uuid,
    _cancel: watch::Sender<()>,
}

#[derive(Deserialize)]
struct Start {
    display: usize,
    preset: String,
    #[serde(default)]
    upload_kbps: Option<u32>,
    #[serde(default)]
    nick: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    hardware: Option<bool>,
    #[serde(skip)]
    target: Option<display::Target>,
    #[serde(default)]
    preview: bool,
    #[serde(skip)]
    audio: audio::Source,
}

#[derive(Deserialize)]
struct Answer {
    id: Uuid,
    code: String,
    #[serde(default)]
    stream: Option<Uuid>,
}

#[derive(Deserialize)]
struct Remove {
    id: Uuid,
    #[serde(default)]
    stream: Option<Uuid>,
}

#[derive(Deserialize)]
struct StreamSelection {
    stream: Option<Uuid>,
}

#[derive(Serialize)]
struct Invitation {
    id: Uuid,
    code: String,
}

#[derive(Serialize)]
struct Configuration {
    displays: Vec<display::Display>,
    presets: &'static [media::Preset],
    audio_source: &'static str,
}

#[derive(Default, Serialize)]
struct Status {
    broadcast: Option<media::BroadcastStatus>,
    broadcasts: Vec<media::BroadcastStatus>,
    error: Option<String>,
    starting: bool,
}

struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        #[derive(Serialize)]
        struct ErrorMessage {
            error: String,
        }
        (
            StatusCode::BAD_REQUEST,
            Json(ErrorMessage {
                error: format!("{:#}", self.0),
            }),
        )
            .into_response()
    }
}

impl Options {
    fn parse() -> Result<Self> {
        let args: Vec<_> = std::env::args().skip(1).collect();
        for arg in &args {
            ensure!(
                matches!(arg.as_str(), "--lan" | "--test-pattern" | "--no-browser"),
                "Opção desconhecida: {arg}"
            );
        }
        Ok(Self {
            lan: args.iter().any(|arg| arg == "--lan"),
            test_pattern: args.iter().any(|arg| arg == "--test-pattern"),
            no_browser: args.iter().any(|arg| arg == "--no-browser"),
        })
    }
}

fn main() {
    let preferences = Preferences::load();
    let log = Diagnostics::open(preferences.log_directory.as_deref());
    if let Err(error) = run(log.clone(), preferences) {
        log.warn(
            "app",
            "O aplicativo não conseguiu iniciar. Consulte também a mensagem no terminal.",
        );
        if let Some(path) = log.view().path {
            eprintln!("Log: {path}");
        }
        eprintln!("Janjinha: {error:#}");
        #[cfg(windows)]
        {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
            let path = log.view().path.unwrap_or_default();
            let text: Vec<_> = format!("{error:#}\n\n{path}")
                .encode_utf16()
                .chain([0])
                .collect();
            let title: Vec<_> = "Janjinha".encode_utf16().chain([0]).collect();
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    text.as_ptr(),
                    title.as_ptr(),
                    MB_ICONERROR,
                )
            };
        }
        std::process::exit(1);
    }
}

fn run(log: Diagnostics, preferences: Preferences) -> Result<()> {
    let options = Options::parse()?;
    #[cfg(windows)]
    {
        display::enable_dpi_awareness();
        media::configure_portable_runtime()?;
    }
    gst::init().context("Falha ao iniciar o GStreamer")?;
    let (major, minor, micro, _) = gst::version();
    log.info(
        "ambiente",
        format_args!(
            "GStreamer {major}.{minor}.{micro} · rede={} · mídia={}",
            if options.lan { "LAN" } else { "P2P com STUN" },
            if options.test_pattern {
                "sintética"
            } else {
                "desktop"
            },
        ),
    );
    media::check_runtime(options.test_pattern)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    if options.no_browser {
        return runtime.block_on(serve(options, log));
    }
    let host = make_host(options, String::new(), log);
    runtime.spawn(monitor(host.clone()));
    let result = desktop::run(host.clone(), runtime.handle().clone(), preferences);
    let _ = host.exit.send(true);
    runtime.block_on(stop(State(host.clone()))).ok();
    host.log.info("app", "Sessão encerrada.");
    result
}

fn make_host(options: Options, address: String, log: Diagnostics) -> Arc<Host> {
    Arc::new(Host {
        options,
        origin: format!("http://{address}"),
        address,
        key: Uuid::new_v4().simple().to_string(),
        session: Mutex::default(),
        exit: watch::Sender::new(false),
        log,
    })
}

async fn serve(options: Options, log: Diagnostics) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let host = make_host(options, listener.local_addr()?.to_string(), log);
    let mut done = host.exit.subscribe();
    tokio::spawn(monitor(host.clone()));
    let router = Router::new()
        .route("/", get(index))
        .route("/style.css", get(style))
        .route("/app.js", get(script))
        .route("/assistir", get(viewer))
        .route("/api/config", get(config))
        .route("/api/status", get(status))
        .route("/api/diagnostics", get(diagnostics_view))
        .route("/api/diagnostics/download", get(diagnostics_download))
        .route("/api/start", post(start))
        .route("/api/stop", post(stop_capture))
        .route("/api/invite", post(invite))
        .route("/api/answer", post(answer))
        .route("/api/remove", post(remove))
        .route("/api/exit", post(exit_app))
        .layer(DefaultBodyLimit::max(100_000))
        .layer(middleware::from_fn_with_state(host.clone(), check_request))
        .with_state(host.clone());
    println!("Janjinha — {}", host.origin);
    if let Some(path) = host.log.view().path {
        println!("Log: {path}");
    }
    println!("Use Sair no painel ou feche esta janela para encerrar a transmissão.");
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = done.wait_for(|exit| *exit) => {},
                _ = tokio::signal::ctrl_c() => {},
            }
            let _ = host.exit.send(true);
            let _ = stop(State(host.clone())).await;
            host.log.info("app", "Sessão encerrada.");
        })
        .await?;
    Ok(())
}

async fn check_request(State(host): State<Arc<Host>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let get = |name| headers.get(name).and_then(|value| value.to_str().ok());
    if get("host") != Some(&host.address)
        || (request.method() == Method::POST
            && (get("origin") != Some(&host.origin) || get("x-nexo-key") != Some(&host.key)))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let standalone_viewer = request.uri().path() == "/assistir";
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    headers.insert(header::X_FRAME_OPTIONS, "DENY".parse().unwrap());
    headers.insert(header::REFERRER_POLICY, "no-referrer".parse().unwrap());
    if !standalone_viewer {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"
                .parse()
                .unwrap(),
        );
    }
    response
}

async fn index(State(host): State<Arc<Host>>) -> Html<String> {
    Html(include_str!("../ui/index.html").replace("__NEXO_KEY__", &host.key))
}

async fn style() -> Response {
    asset("text/css; charset=utf-8", include_str!("../ui/style.css"))
}

async fn script() -> Response {
    asset(
        "application/javascript; charset=utf-8",
        include_str!("../ui/app.js"),
    )
}

fn asset(content_type: &'static str, content: &'static str) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(content))
        .unwrap()
}

async fn viewer() -> Html<&'static str> {
    Html(include_str!("../ui/assistir.html"))
}

async fn config(State(host): State<Arc<Host>>) -> Json<Configuration> {
    let demo = host.options.test_pattern;
    let displays = tokio::task::spawn_blocking(move || display::list(demo))
        .await
        .unwrap_or_default();
    Json(Configuration {
        displays,
        presets: PRESETS,
        audio_source: if demo {
            "Tom estéreo de teste"
        } else if cfg!(windows) {
            "Áudio da saída padrão do Windows"
        } else {
            "Áudio da saída padrão (PulseAudio ou PipeWire)"
        },
    })
}

async fn diagnostics_view(State(host): State<Arc<Host>>) -> Json<diagnostics::LogView> {
    Json(host.log.view())
}

async fn diagnostics_download(State(host): State<Arc<Host>>) -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=janjinha.log",
            ),
        ],
        host.log.export(),
    )
        .into_response()
}

async fn status(State(host): State<Arc<Host>>) -> ApiResult<Status> {
    operation(host, |session, _| Ok(session.status())).await
}

async fn start(State(host): State<Arc<Host>>, Json(start): Json<Start>) -> ApiResult<()> {
    tokio::spawn(start_broadcast(host, start))
        .await
        .context("Falha interna ao iniciar a transmissão.")
        .and_then(|result| result)
        .map(|_| Json(()))
        .map_err(ApiError)
}

async fn start_broadcast(host: Arc<Host>, start: Start) -> Result<Uuid> {
    let (display, quality, id, parallel, title, mut cancel) =
        with_session(host.clone(), move |session, host| {
            session.poll();
            ensure!(!*host.exit.borrow(), "O aplicativo está sendo encerrado.");
            ensure!(
                session.starting.is_none(),
                "Aguarde a seleção da captura em andamento."
            );
            let display = display::list(host.options.test_pattern)
                .into_iter()
                .find(|display| {
                    start.target.map_or(display.id == start.display, |target| {
                        display.target == target
                    })
                })
                .context("Essa fonte não está disponível. Atualize a lista.")?;
            let quality = Quality::select(&start.preset, start.upload_kbps)?;
            let id = Uuid::new_v4();
            session.next_capture += 1;
            let title = signal::stream_title(&start.title)
                .unwrap_or_else(|| format!("Captura {}", session.next_capture));
            let (sender, cancel) = watch::channel(());
            session.error = None;
            session.starting = Some(Starting {
                id,
                _cancel: sender,
            });
            host.log.for_stream(id).info(
                "captura",
                format_args!(
                    "Preparando captura · {} · qualidade={}",
                    display.target.name(),
                    quality.label()
                ),
            );
            Ok((
                display,
                quality,
                id,
                session.broadcasts.len() + 1,
                title,
                cancel,
            ))
        })
        .await?;

    let log = host.log.for_stream(id);
    let capture = tokio::select! {
        prepared = tokio::time::timeout(Duration::from_secs(120), Capture::prepare(display, &log)) => {
            prepared.context("O seletor de captura demorou para responder. Tente novamente.").and_then(|result| result)
        }
        _ = cancel.changed() => Err(anyhow::anyhow!("A preparação da captura foi cancelada.")),
    };
    let result = match capture {
        Ok(capture) => {
            let log = log.clone();
            let lan = host.options.lan;
            let nick = signal::nickname(&start.nick).unwrap_or_else(|| "Janjinha".into());
            let options = BroadcastOptions {
                id,
                title,
                nick,
                quality,
                lan,
                hardware: start.hardware.unwrap_or(true),
                preview: start.preview,
                parallel,
            };
            tokio::task::spawn_blocking(move || {
                Broadcast::start(capture, start.audio, options, log)
            })
            .await
            .context("Falha interna ao abrir a captura.")
            .and_then(|result| result)
        }
        Err(error) => Err(error),
    };
    with_session(host, move |session, _| {
        if session.starting.as_ref().map(|starting| starting.id) != Some(id) {
            bail!("A preparação da captura foi cancelada.");
        }
        session.starting = None;
        match result {
            Ok(broadcast) => session.broadcasts.push(broadcast),
            Err(error) => {
                log.warn("captura", format_args!("{error:#}"));
                session.error = Some(error.to_string());
                return Err(error);
            }
        }
        Ok(id)
    })
    .await
}

async fn stop(State(host): State<Arc<Host>>) -> ApiResult<()> {
    operation(host, |session, host| {
        if let Some(starting) = session.starting.take() {
            host.log
                .for_stream(starting.id)
                .info("captura", "Preparação cancelada.");
        }
        *session = Session::default();
        Ok(())
    })
    .await
}

async fn stop_capture(
    State(host): State<Arc<Host>>,
    selection: Option<Json<StreamSelection>>,
) -> ApiResult<()> {
    if let Some(id) = selection.and_then(|selection| selection.stream) {
        stop_stream(host, id).await.map(Json).map_err(ApiError)
    } else {
        stop(State(host)).await
    }
}

async fn cancel_capture(host: Arc<Host>) -> Result<()> {
    with_session(host, |session, host| {
        if let Some(starting) = session.starting.take() {
            host.log
                .for_stream(starting.id)
                .info("captura", "Preparação cancelada.");
        }
        Ok(())
    })
    .await
}

async fn stop_stream(host: Arc<Host>, id: Uuid) -> Result<()> {
    with_session(host, move |session, _| {
        session.broadcasts.retain(|broadcast| broadcast.id() != id);
        Ok(())
    })
    .await
}

async fn invite(
    State(host): State<Arc<Host>>,
    selection: Option<Json<StreamSelection>>,
) -> ApiResult<Invitation> {
    invite_stream(host, selection.and_then(|value| value.stream)).await
}

async fn invite_stream(host: Arc<Host>, stream: Option<Uuid>) -> ApiResult<Invitation> {
    operation(host, move |session, host| {
        let (id, code) = session.active(stream)?.invite().inspect_err(|_| {
            host.log.warn(
                "webrtc",
                "Falha ao gerar um convite. Verifique o estado da captura e a rede.",
            );
        })?;
        Ok(Invitation { id, code })
    })
    .await
}

async fn answer(State(host): State<Arc<Host>>, Json(answer): Json<Answer>) -> ApiResult<()> {
    operation(host, move |session, host| {
        let decoded = Signal::decode(&answer.code, Kind::Answer).and_then(|signal| {
            ensure!(
                signal.id == answer.id,
                "Essa resposta pertence a outro convite."
            );
            Ok(signal)
        });
        let signal = decoded.inspect_err(|_| {
            host.log
                .warn("webrtc", "Código de resposta inválido ou de outro convite.");
        })?;
        session
            .active(answer.stream)?
            .answer(signal)
            .inspect_err(|_| {
                host.log
                    .warn("webrtc", "Não foi possível aplicar a resposta ao convite.");
            })
    })
    .await
}

async fn remove(State(host): State<Arc<Host>>, Json(remove): Json<Remove>) -> ApiResult<()> {
    operation(host, move |session, _| {
        session.active(remove.stream)?.remove(remove.id);
        Ok(())
    })
    .await
}

async fn exit_app(State(host): State<Arc<Host>>) -> ApiResult<()> {
    let result = stop(State(host.clone())).await?;
    let _ = host.exit.send(true);
    Ok(result)
}

async fn operation<T: Send + 'static>(
    host: Arc<Host>,
    action: impl FnOnce(&mut Session, &Host) -> Result<T> + Send + 'static,
) -> ApiResult<T> {
    with_session(host, action).await.map(Json).map_err(ApiError)
}

async fn with_session<T: Send + 'static>(
    host: Arc<Host>,
    action: impl FnOnce(&mut Session, &Host) -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let mut session = host
            .session
            .lock()
            .map_err(|_| anyhow::anyhow!("Reabra a Janjinha."))?;
        action(&mut session, &host)
    })
    .await
    .context("Falha interna do aplicativo.")?
}

async fn monitor(host: Arc<Host>) {
    let mut done = host.exit.subscribe();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    loop {
        if *done.borrow() {
            return;
        }
        tokio::select! {
            _ = done.changed() => continue,
            _ = ticker.tick() => {
                let host = host.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    if let Ok(mut session) = host.session.try_lock() {
                        session.poll();
                    }
                }).await;
            }
        }
    }
}

impl Session {
    fn status(&self) -> Status {
        let broadcasts: Vec<_> = self.broadcasts.iter().map(Broadcast::status).collect();
        Status {
            broadcast: broadcasts.first().cloned(),
            broadcasts,
            error: self.error.clone(),
            starting: self.starting.is_some(),
        }
    }

    fn poll(&mut self) {
        let viewers = self.broadcasts.iter().map(Broadcast::viewer_count).sum();
        self.broadcasts.retain_mut(|broadcast| {
            if let Some(error) = broadcast.media_error() {
                broadcast.log_failure(&error);
                self.error = Some(error);
                false
            } else {
                broadcast.monitor(viewers);
                true
            }
        });
    }

    fn active(&mut self, stream: Option<Uuid>) -> Result<&mut Broadcast> {
        self.poll();
        self.broadcasts
            .iter_mut()
            .find(|broadcast| stream.is_none_or(|id| broadcast.id() == id))
            .context("Inicie a transmissão primeiro.")
    }
}
