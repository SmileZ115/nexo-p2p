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
mod network;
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
use janjinha_core::codec::VideoFormat;
use media::{Broadcast, BroadcastOptions, PRESETS};
use preferences::{OpusSettings, Preferences, VideoEncoder};
use quality::{Quality, VideoProfile};
use signal::{Kind, Signal};

type ApiResult<T> = Result<Json<T>, ApiError>;

enum BenchMode {
    Pub,
    Sub(String),
}

struct Options {
    lan: bool,
    test_pattern: bool,
    no_browser: bool,
    room_invite: Option<String>,
    bench: Option<BenchMode>,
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
        let mut args = std::env::args().skip(1);
        let mut options = Self {
            lan: false,
            test_pattern: false,
            no_browser: false,
            room_invite: None,
            bench: None,
        };
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--lan" => options.lan = true,
                "--test-pattern" => options.test_pattern = true,
                "--no-browser" => options.no_browser = true,
                "--moq-bench-pub" => options.bench = Some(BenchMode::Pub),
                "--moq-bench-sub" => {
                    let offer = args
                        .next()
                        .context("Informe o código de oferta após --moq-bench-sub.")?;
                    options.bench = Some(BenchMode::Sub(offer));
                }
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
    if let Some(bench) = options.bench {
        return run_moq_bench(log, options.lan, bench);
    }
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
    if !options.lan {
        // Opens the media endpoint now, so the relay link is up before the
        // first broadcast, and tells the settings screen about the network.
        runtime.spawn(network::watch(log.clone()));
    }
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
                "moq",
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
                .warn("moq", "Código de resposta inválido ou de outro convite.");
        })?;
        session
            .active(answer.stream)?
            .answer(signal)
            .inspect_err(|_| {
                host.log
                    .warn("moq", "Não foi possível aplicar a resposta ao convite.");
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

fn bench_cpu_ms() -> f64 {
    #[cfg(unix)]
    {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) } == 0 {
            let u = unsafe { usage.assume_init() };
            let user = u.ru_utime.tv_sec as f64 * 1000.0 + u.ru_utime.tv_usec as f64 / 1000.0;
            let sys = u.ru_stime.tv_sec as f64 * 1000.0 + u.ru_stime.tv_usec as f64 / 1000.0;
            return user + sys;
        }
    }
    0.0
}

fn bench_secs() -> u64 {
    std::env::var("JANJINHA_LOOPBACK_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(5)
        .clamp(1, 600)
}

fn run_moq_bench(log: Diagnostics, lan: bool, mode: BenchMode) -> Result<()> {
    let runtime = tokio::runtime::Runtime::new()?;
    moq::init_runtime(runtime.handle().clone());
    match mode {
        BenchMode::Pub => run_moq_bench_pub(log, lan, &runtime),
        BenchMode::Sub(code) => run_moq_bench_sub(log, lan, code, &runtime),
    }
}

fn run_moq_bench_pub(
    log: Diagnostics,
    lan: bool,
    runtime: &tokio::runtime::Runtime,
) -> Result<()> {
    let secs = bench_secs();
    let fps: u32 = std::env::var("JANJINHA_BENCH_FPS")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(30)
        .clamp(5, 120);
    let stream_id = Uuid::new_v4();
    let publisher = moq::Publisher::start(
        stream_id,
        lan,
        "VP8".to_owned(),
        1280,
        720,
        fps,
        true,
        log.clone(),
        Arc::new(|| {}),
    )?;
    let offer = publisher.create_invite(4)?;
    let code = signal::Signal {
        kind: signal::Kind::Offer,
        id: Uuid::new_v4(),
        sdp: serde_json::to_string(&offer)?,
        lan,
        nick: Some("bench-pub".into()),
        title: Some("Teste B".into()),
    }
    .encode()?;
    println!("OFFER:{code}");
    let _ = std::io::Write::flush(&mut std::io::stdout());

    runtime.block_on(async move {
        let wait_start = std::time::Instant::now();
        while !publisher.peers_snapshot().iter().any(|p| {
            !matches!(
                p.conn_state(),
                moq::ConnState::Connecting | moq::ConnState::Disconnected
            )
        }) {
            if wait_start.elapsed() > Duration::from_secs(60) {
                bail!("Timeout aguardando assinante conectar no --moq-bench-pub");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Pequena folga para o subscriber abrir os tracks de vídeo e áudio.
        tokio::time::sleep(Duration::from_millis(150)).await;

        let cpu0 = bench_cpu_ms();
        let total_frames = secs * fps as u64;
        let frame_interval = Duration::from_secs_f64(1.0 / fps as f64);
        let start = std::time::Instant::now();
        let mut next_audio_ms = 0u64;

        for idx in 0..total_frames {
            let target = start + frame_interval.mul_f64(idx as f64);
            let now = std::time::Instant::now();
            if target > now {
                tokio::time::sleep(target - now).await;
            }
            let pts_ms = (idx * 1000) / fps as u64;
            let keyframe = idx % (fps as u64 * 2) == 0;
            let epoch_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            let mut payload = vec![0xABu8; 2048];
            payload[..8].copy_from_slice(&epoch_ms.to_le_bytes());
            publisher.push_video(VideoFormat::Vp8, pts_ms, keyframe, payload);

            while next_audio_ms <= pts_ms {
                publisher.push_audio(next_audio_ms, vec![0x11u8; 160]);
                next_audio_ms += 20;
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let cpu_ms = bench_cpu_ms() - cpu0;
        println!("TESTE_B_PUB_DONE frames={total_frames} secs={secs} fps={fps} cpu_ms={cpu_ms:.2}");
        Ok(())
    })
}

fn run_moq_bench_sub(
    log: Diagnostics,
    lan: bool,
    code: String,
    runtime: &tokio::runtime::Runtime,
) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    let secs = bench_secs();
    let sig = signal::Signal::decode(&code, signal::Kind::Offer)?;
    let offer: moq::MoqOffer = serde_json::from_str(&sig.sdp)?;
    let net: metrics::SharedNetwork = Default::default();
    let latencies = Arc::new(Mutex::new(Vec::<f64>::new()));
    let video_frames = Arc::new(AtomicU64::new(0));
    let audio_frames = Arc::new(AtomicU64::new(0));
    let first_frame_ms = Arc::new(Mutex::new(None::<f64>));
    let last_rx_ms = Arc::new(AtomicU64::new(0));

    let t0 = std::time::Instant::now();
    let v_count = video_frames.clone();
    let a_count = audio_frames.clone();
    let lats = latencies.clone();
    let first_ref = first_frame_ms.clone();
    let last_ref = last_rx_ms.clone();

    let sub = moq::spawn_subscriber(
        offer,
        sig.lan || lan,
        "bench-sub".into(),
        log.clone(),
        net.clone(),
        // Counts frames without decoding them.
        VideoFormat::ALL.to_vec(),
        moq::SubscriberCallbacks {
            on_video: Arc::new(move |_format, _pts, _kf, payload| {
                let now_elapsed = t0.elapsed().as_secs_f64() * 1000.0;
                last_ref.store(now_elapsed as u64, Relaxed);
                if let Ok(mut f) = first_ref.lock()
                    && f.is_none()
                {
                    *f = Some(now_elapsed);
                }
                v_count.fetch_add(1, Relaxed);
                if payload.len() >= 8 {
                    let sent_ms = u64::from_le_bytes(payload[..8].try_into().unwrap());
                    let now_epoch = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64;
                    let lat = now_epoch.saturating_sub(sent_ms) as f64;
                    if let Ok(mut list) = lats.lock() {
                        list.push(lat);
                    }
                }
            }),
            on_audio: Arc::new(move |_pts, _payload| {
                a_count.fetch_add(1, Relaxed);
            }),
        },
    )?;

    runtime.block_on(async move {
        let cpu0 = bench_cpu_ms();
        let mut connect_ms = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(secs + 20);
        while std::time::Instant::now() < deadline {
            if connect_ms.is_none()
                && !matches!(
                    sub.conn_state(),
                    moq::ConnState::Connecting | moq::ConnState::Disconnected
                )
            {
                connect_ms = Some(t0.elapsed().as_secs_f64() * 1000.0);
            }
            let got = video_frames.load(Relaxed);
            let idle_ms = (t0.elapsed().as_secs_f64() * 1000.0) as u64
                - last_rx_ms.load(Relaxed);
            if got > 0 && t0.elapsed() >= Duration::from_secs(secs) && idle_ms >= 1000 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let cpu_ms = bench_cpu_ms() - cpu0;
        let elapsed_s = t0.elapsed().as_secs_f64();
        let cpu_pct = (cpu_ms / (elapsed_s * 1000.0)) * 100.0;
        let v_got = video_frames.load(Relaxed);
        let a_got = audio_frames.load(Relaxed);
        let rtt = net.lock().unwrap().video.rtt_ms;
        let first_ms = first_frame_ms.lock().unwrap().unwrap_or(0.0);
        let conn_ms = connect_ms.unwrap_or(0.0);
        let fps = v_got as f64 / secs as f64;

        let raw_lats = latencies.lock().unwrap().clone();
        let cp1 = raw_lats.first().copied();
        let cp100 = raw_lats.get(99).copied();
        let cp1000 = raw_lats.get(999).copied();
        let cp10000 = raw_lats.get(9999).copied();
        let mut sorted = raw_lats;
        sorted.sort_by(|a, b| a.total_cmp(b));
        let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
        let p99 = sorted
            .get((sorted.len().saturating_mul(99)) / 100)
            .copied()
            .unwrap_or(0.0);
        let max_lat = sorted.last().copied().unwrap_or(0.0);
        let hist = [
            sorted.iter().filter(|&&v| v < 5.0).count(),
            sorted.iter().filter(|&&v| (5.0..15.0).contains(&v)).count(),
            sorted.iter().filter(|&&v| (15.0..50.0).contains(&v)).count(),
            sorted.iter().filter(|&&v| (50.0..150.0).contains(&v)).count(),
            sorted.iter().filter(|&&v| v >= 150.0).count(),
        ];

        log.info(
            "baseline",
            format_args!(
                "mode=two_process_moq secs={secs} connect_ms={conn_ms:.2} first_frame_ms={first_ms:.2} video={v_got} audio={a_got} fps={fps:.1} p50_ms={p50:.2} p99_ms={p99:.2} max_ms={max_lat:.2} hist_lt5_5_15_50_150_ge150={hist:?} rtt_ms={rtt:?} cpu_pct={cpu_pct:.1}% cp=({cp1:?},{cp100:?},{cp1000:?},{cp10000:?})"
            ),
        );
        println!(
            "TESTE_B_TWO_PROCESS secs={secs} connect_ms={conn_ms:.2} first_frame_ms={first_ms:.2} video_frames={v_got} audio_frames={a_got} fps={fps:.1} p50_ms={p50:.2} p99_ms={p99:.2} max_ms={max_lat:.2} hist={hist:?} rtt_ms={rtt:?} cpu_ms={cpu_ms:.2} cpu_pct={cpu_pct:.1}% checkpoints=({cp1:?},{cp100:?},{cp1000:?},{cp10000:?})"
        );
        ensure!(v_got > 0, "Nenhum frame de vídeo recebido no Teste B");
        Ok(())
    })
}
