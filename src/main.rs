#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod camera;
mod capture;
mod desktop;
mod diagnostics;
mod direct;
mod directory;
mod display;
mod integrity;
mod media;
mod metrics;
mod moq;
mod nostr;
mod preferences;
mod preview;
mod profile;
mod quality;
mod report;
mod room;
mod signal;
mod updater;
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

use capture::{Capture, CaptureSource};
use diagnostics::Diagnostics;
use media::{Broadcast, BroadcastOptions, PRESETS};
use preferences::{OpusSettings, Preferences, VideoEncoder};
use quality::{Quality, VideoProfile};
use signal::{Kind, Signal};

type ApiResult<T> = Result<Json<T>, ApiError>;

struct Options {
    lan: bool,
    test_pattern: bool,
    no_browser: bool,
    room_invite: Option<String>,
}

struct Host {
    options: Options,
    opus: OpusSettings,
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
    stream: Uuid,
    _cancel: watch::Sender<()>,
}

#[derive(Default, Deserialize)]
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
    #[serde(skip)]
    kind: Option<display::Kind>,
    #[serde(skip)]
    performance: Option<quality::Performance>,
    #[serde(default)]
    preview: bool,
    #[serde(default)]
    custom: Option<VideoProfile>,
    #[serde(default)]
    adaptive: bool,
    #[serde(default)]
    encoder: VideoEncoder,
    #[serde(default)]
    opus: Option<OpusSettings>,
    #[serde(default)]
    change: Option<SourceChange>,
    #[serde(default = "sound_on")]
    sound: bool,
    #[serde(skip)]
    audio: audio::Source,
    #[serde(skip)]
    prepared: Option<Capture>,
    #[serde(skip)]
    camera_effects: camera::Effects,
}

fn sound_on() -> bool {
    true
}

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
enum SourceChange {
    Audio { id: Uuid },
    Video { id: Uuid },
    Quality { id: Uuid },
}

impl SourceChange {
    fn id(self) -> Uuid {
        match self {
            Self::Audio { id } | Self::Video { id } | Self::Quality { id } => id,
        }
    }
}

enum CapturePlan {
    Prepared(Capture),
    Select(display::Display, Option<display::Kind>),
    Reopen(CaptureSource),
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
    audio_kbps: u32,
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
        let mut options = Self {
            lan: false,
            test_pattern: false,
            no_browser: false,
            room_invite: None,
        };
        for arg in args {
            match arg.as_str() {
                "--lan" => options.lan = true,
                "--test-pattern" => options.test_pattern = true,
                "--no-browser" => options.no_browser = true,
                link if room::is_invite(link) && options.room_invite.is_none() => {
                    options.room_invite = Some(arg);
                }
                _ => bail!(
                    "Opção desconhecida. Use um link de sala ou uma opção indicada no README."
                ),
            }
        }
        Ok(options)
    }
}

fn main() {
    let preferences = Preferences::load();
    let log = Diagnostics::open(preferences.log_directory.as_deref());
    let panic_log = log.clone();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map_or_else(|| "desconhecido".to_owned(), |loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()));
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("pânico sem mensagem");
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("sem-nome");
        panic_log.panic(format_args!("thread={name} · local={location} · {message}"));
        default_hook(info);
    }));
    if let Err(error) = run(log.clone(), preferences) {
        log.warn(
            "app",
            format_args!("Falha ao iniciar o Janjinha · {error:#}"),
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
    media::set_saved_turn(preferences.turn.clone());
    directory::set_saved_endpoint(preferences.directory.clone());
    #[cfg(windows)]
    {
        display::enable_dpi_awareness();
        media::configure_portable_runtime()?;
    }
    if std::env::var_os("GST_DEBUG").is_none()
        && let Some(level) = std::env::var_os("JANJINHA_GST_DEBUG").filter(|v| !v.is_empty())
    {
        // Executed before gst::init() spawns GStreamer threads.
        unsafe {
            std::env::set_var("GST_DEBUG", level);
        }
    }
    gst::init().context("Falha ao iniciar o GStreamer")?;
    let (major, minor, micro, _) = gst::version();
    let gst_debug = std::env::var("GST_DEBUG").ok().filter(|v| !v.trim().is_empty());
    log.environment(
        "ambiente",
        format_args!(
            "GStreamer {major}.{minor}.{micro} · transporte=MoQ/Iroh · mídia={}{}",
            if options.test_pattern {
                "sintética"
            } else {
                "desktop"
            },
            gst_debug.map_or_else(String::new, |d| format!(" · GST_DEBUG={d}")),
        ),
    );
    media::record_runtime(&log);
    media::check_runtime(options.test_pattern)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    moq::init_runtime(runtime.handle().clone());
    nostr::init_runtime(runtime.handle().clone());
    #[cfg(target_os = "linux")]
    if !options.test_pattern {
        let log = log.clone();
        runtime.spawn_blocking(move || audio::record_environment(&log));
    }
    if options.no_browser {
        return runtime.block_on(serve(options, preferences.opus, log));
    }
    let host = make_host(options, String::new(), preferences.opus, log);
    runtime.spawn(monitor(host.clone()));
    let result = desktop::run(host.clone(), runtime.handle().clone(), preferences);
    let _ = host.exit.send(true);
    runtime.block_on(stop(State(host.clone()))).ok();
    host.log.info("app", "Sessão encerrada.");
    result
}

fn make_host(options: Options, address: String, opus: OpusSettings, log: Diagnostics) -> Arc<Host> {
    Arc::new(Host {
        options,
        opus,
        origin: format!("http://{address}"),
        address,
        key: Uuid::new_v4().simple().to_string(),
        session: Mutex::default(),
        exit: watch::Sender::new(false),
        log,
    })
}

async fn serve(options: Options, opus: OpusSettings, log: Diagnostics) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let host = make_host(options, listener.local_addr()?.to_string(), opus, log);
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
        audio_kbps: host.opus.kbps,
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
    let change = start.change;
    let prepared = with_session(host.clone(), move |session, host| {
        reserve_capture(session, host, start)
    })
    .await?;
    let Some(prepared) = prepared else {
        return Ok(change.context("Transmissão indisponível.")?.id());
    };
    let id = prepared.options.id;
    let ticket = prepared.ticket;
    let log = host.log.for_stream(id);
    let result = open_broadcast(prepared, log.clone()).await;
    with_session(host, move |session, _| {
        finish_broadcast(session, change, ticket, id, result, log)
    })
    .await
}

struct PreparedBroadcast {
    plan: CapturePlan,
    options: BroadcastOptions,
    audio: Option<audio::Source>,
    ticket: Uuid,
    cancel: watch::Receiver<()>,
}

fn capture_plan(start: &mut Start, test_pattern: bool) -> Result<CapturePlan> {
    if let Some(capture) = start.prepared.take() {
        return Ok(CapturePlan::Prepared(capture));
    }
    display::list(test_pattern)
        .into_iter()
        .find(|display| {
            start.target.map_or(display.id == start.display, |target| {
                display.target == target
            })
        })
        .filter(|display| start.kind.is_none_or(|kind| display.target.supports(kind)))
        .map(|display| CapturePlan::Select(display, start.kind))
        .context("Essa fonte não está disponível. Atualize a lista.")
}

fn reserve_capture(
    session: &mut Session,
    host: &Host,
    mut start: Start,
) -> Result<Option<PreparedBroadcast>> {
    let change = start.change;
    let sound = start.sound.then(|| std::mem::take(&mut start.audio));
    session.poll();
    ensure!(!*host.exit.borrow(), "O aplicativo está sendo encerrado.");
    ensure!(
        session.starting.is_none(),
        "Aguarde a seleção da captura em andamento."
    );
    let (plan, options, audio) = if let Some(change) = change {
        let broadcast = session.active(Some(change.id()))?;
        let (mut options, source, old_audio) = broadcast.replacement()?;
        if matches!(change, SourceChange::Video { .. }) {
            options.camera_effects = start.camera_effects;
        }
        match change {
            SourceChange::Audio { .. } => (CapturePlan::Reopen(source), options, sound),
            SourceChange::Video { .. } => (
                capture_plan(&mut start, host.options.test_pattern)?,
                options,
                old_audio,
            ),
            SourceChange::Quality { .. } => {
                let quality = if let Some(profile) = start.custom {
                    let preset = profile.preset();
                    let quality = Quality::Custom {
                        preset,
                        adaptive: start.adaptive,
                        upload_kbps: start.upload_kbps,
                    };
                    if broadcast.update_bitrate(preset, quality)? {
                        session.error = None;
                        return Ok(None);
                    }
                    quality
                } else {
                    Quality::select(&start.preset, start.upload_kbps)?
                };
                options.quality = quality;
                (CapturePlan::Reopen(source), options, old_audio)
            }
        }
    } else {
        let options = new_broadcast_options(session, &mut start, host)?;
        (
            capture_plan(&mut start, host.options.test_pattern)?,
            options,
            sound,
        )
    };
    let ticket = Uuid::new_v4();
    let (sender, cancel) = watch::channel(());
    session.error = None;
    session.starting = Some(Starting {
        id: ticket,
        stream: options.id,
        _cancel: sender,
    });
    let stage = match change {
        Some(SourceChange::Quality { .. }) => "Aplicando perfil de qualidade",
        Some(_) => "Preparando troca de fonte",
        None => "Preparando captura",
    };
    host.log.for_stream(options.id).info(
        "captura",
        format_args!("{stage} · qualidade={}", options.quality.label()),
    );
    Ok(Some(PreparedBroadcast {
        plan,
        options,
        audio,
        ticket,
        cancel,
    }))
}

fn new_broadcast_options(
    session: &mut Session,
    start: &mut Start,
    host: &Host,
) -> Result<BroadcastOptions> {
    let lan = host.options.lan;
    ensure!(
        session.broadcasts.len() < room::MAX_STREAMS_PER_MEMBER,
        "O limite de capturas simultâneas foi alcançado."
    );
    let quality = match start.custom {
        Some(custom) => Quality::Custom {
            preset: custom.preset(),
            adaptive: start.adaptive,
            upload_kbps: start.upload_kbps,
        },
        None => Quality::select(&start.preset, start.upload_kbps.or(lan.then_some(100_000)))?,
    };
    if session.broadcasts.is_empty() {
        session.next_capture = 0;
    }
    session.next_capture += 1;
    let title = signal::stream_title(&start.title).unwrap_or_else(|| {
        let source = start.kind.map_or("Captura", display::Kind::title);
        format!("{source} {}", session.next_capture)
    });
    let nick = signal::nickname(&start.nick).unwrap_or_else(|| "Janjinha".into());
    Ok(BroadcastOptions {
        id: Uuid::new_v4(),
        title,
        nick,
        quality,
        performance: start.performance.take(),
        lan,
        hardware: start.hardware.unwrap_or(true),
        encoder: start.encoder,
        opus: start.opus.unwrap_or(host.opus),
        revision: 0,
        preview: start.preview,
        parallel: session.broadcasts.len() + 1,
        camera_effects: start.camera_effects,
    })
}

async fn open_broadcast(prepared: PreparedBroadcast, log: Diagnostics) -> Result<Broadcast> {
    let PreparedBroadcast {
        plan,
        options,
        audio,
        mut cancel,
        ..
    } = prepared;
    let prepare = async {
        match plan {
            CapturePlan::Prepared(capture) => Ok(capture),
            CapturePlan::Select(display, kind) => Capture::prepare(display, kind, &log).await,
            CapturePlan::Reopen(source) => source.reopen().await,
        }
    };
    let capture = tokio::select! {
        prepared = tokio::time::timeout(Duration::from_secs(120), prepare) => {
            prepared.context("A seleção da captura demorou para responder.").and_then(|result| result)
        }
        _ = cancel.changed() => Err(anyhow::anyhow!("A preparação da captura foi cancelada.")),
    };
    match capture {
        Ok(capture) => {
            let log = log.clone();
            tokio::task::spawn_blocking(move || Broadcast::start(capture, audio, options, log))
                .await
                .context("Falha interna ao abrir a captura.")
                .and_then(|result| result)
        }
        Err(error) => Err(error),
    }
}

fn finish_broadcast(
    session: &mut Session,
    change: Option<SourceChange>,
    ticket: Uuid,
    id: Uuid,
    result: Result<Broadcast>,
    log: Diagnostics,
) -> Result<Uuid> {
    ensure!(
        session
            .starting
            .as_ref()
            .is_some_and(|starting| starting.id == ticket),
        "A preparação da captura foi cancelada."
    );
    session.starting = None;
    match result {
        Ok(broadcast) if change.is_some() => {
            let old = session
                .broadcasts
                .iter_mut()
                .find(|item| item.id() == id)
                .context("A transmissão foi encerrada durante a troca de fonte.")?;
            *old = broadcast;
            log.info(
                "captura",
                if matches!(change, Some(SourceChange::Quality { .. })) {
                    "Qualidade alterada."
                } else {
                    "Fonte alterada."
                },
            );
        }
        Ok(broadcast) => session.broadcasts.push(broadcast),
        Err(error) => {
            log.warn("captura", format_args!("{error:#}"));
            session.error = Some(error.to_string());
            return Err(error);
        }
    }
    Ok(id)
}

async fn stop(State(host): State<Arc<Host>>) -> ApiResult<()> {
    operation(host, |session, host| {
        if let Some(starting) = session.starting.take() {
            host.log
                .for_stream(starting.stream)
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
                .for_stream(starting.stream)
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
    let selection = selection
        .map(|value| value.0)
        .unwrap_or(StreamSelection { stream: None });
    invite_stream(host, selection.stream).await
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
            .map_err(|_| anyhow::anyhow!("Reabra o Janjinha."))?;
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
