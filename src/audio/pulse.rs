use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use gst::prelude::*;
use libpulse_binding::{
    callbacks::ListResult,
    context::{
        self, FlagSet,
        introspect::SinkInputInfo,
        subscribe::{Facility, InterestMaskSet, Operation},
    },
    def::BufferAttr,
    mainloop::standard::{IterateResult, Mainloop},
    proplist::{Proplist, properties},
    sample::{Format, Spec},
    stream::{self, PeekResult, Stream},
};

use super::{App, Source};
use crate::{
    capture::require,
    diagnostics::{Diagnostics, label},
};

const PULSE_TIMEOUT: Duration = Duration::from_secs(3);
const BYTES_PER_SECOND: u32 = 48_000 * 2 * 2;
const FRAGMENT: u32 = BYTES_PER_SECOND / 100;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Target {
    key: String,
}

#[derive(Clone, Copy)]
struct SinkInput {
    index: u32,
    sink: u32,
}

fn sink_input_identity(input: &SinkInputInfo<'_>) -> (String, String, Option<String>) {
    let application = input.proplist.get_str(properties::APPLICATION_NAME);
    let binary = input
        .proplist
        .get_str(properties::APPLICATION_PROCESS_BINARY);
    let process = input.proplist.get_str(properties::APPLICATION_PROCESS_ID);
    let (key, label) = application_identity(
        application.as_deref(),
        binary.as_deref(),
        process.as_deref(),
        input.name.as_deref(),
    );
    (key, label, binary)
}

pub fn record_environment(log: &Diagnostics) {
    let inspect = || -> Result<()> {
        let stop = AtomicBool::new(false);
        let mut pulse = Pulse::connect(&stop)?;
        let info = Rc::new(RefCell::new(None));
        let reply = info.clone();
        let _request = pulse.context.introspect().get_server_info(move |server| {
            *reply.borrow_mut() = Some(format!(
                "Servidor={} · versão={} · áudio padrão={} Hz, {} canais",
                label(server.server_name.as_deref().unwrap_or_default()),
                label(server.server_version.as_deref().unwrap_or_default()),
                server.sample_spec.rate,
                server.sample_spec.channels,
            ));
        });
        pulse.wait(
            &stop,
            "O servidor de áudio não informou a versão.",
            |_| info.borrow().is_some(),
        )?;
        if let Some(info) = info.take() {
            log.environment("áudio", info);
        }
        Ok(())
    };
    if let Err(error) = inspect() {
        log.warn("áudio", format_args!("Sondagem do servidor · {error:#}"));
    }
}

pub(super) fn applications() -> Result<Vec<App>> {
    let stop = AtomicBool::new(false);
    let mut pulse = Pulse::connect(&stop)?;
    let streams = pulse.query(&stop, |context, result| {
        context.introspect().get_sink_input_info_list(move |item| {
            result.read(item, |input| {
                let (key, label, binary) = sink_input_identity(input);
                Candidate {
                    key,
                    label,
                    icon_name: input
                        .proplist
                        .get_str(properties::APPLICATION_ICON_NAME)
                        .or(binary),
                }
            })
        })
    })?;
    let mut applications = HashMap::<String, Candidate>::new();
    for candidate in streams {
        applications
            .entry(candidate.key.clone())
            .and_modify(|current| {
                if current.icon_name.is_none() {
                    current.icon_name = candidate.icon_name.clone();
                }
            })
            .or_insert(candidate);
    }
    for key in running_audio_apps() {
        applications
            .entry(key.clone())
            .or_insert_with(|| Candidate {
                label: pretty_application_name(&key),
                key,
                icon_name: None,
            });
    }
    Ok(applications
        .into_values()
        .map(|candidate| App {
            icon: find_application_icon(
                candidate.icon_name.as_deref(),
                &candidate.key,
                &candidate.label,
            ),
            label: candidate.label,
            key: candidate.key.clone(),
            target: Target { key: candidate.key },
        })
        .collect())
}

struct Candidate {
    key: String,
    label: String,
    icon_name: Option<String>,
}

fn application_identity(
    application: Option<&str>,
    binary: Option<&str>,
    process: Option<&str>,
    fallback: Option<&str>,
) -> (String, String) {
    let binary = binary.map(clean_binary).filter(|name| !name.is_empty());
    let application = application.map(str::trim).filter(|name| !name.is_empty());
    let generic = application.is_none_or(generic_stream_name);
    let label = if generic {
        binary
            .as_deref()
            .map(pretty_application_name)
            .or_else(|| fallback.map(str::to_owned))
            .unwrap_or_else(|| "Aplicativo".into())
    } else {
        application.unwrap().to_owned()
    };
    let identity = binary
        .filter(|name| name != "electron")
        .unwrap_or_else(|| label.to_lowercase());
    let key = if identity == "aplicativo" {
        process.map_or(identity.clone(), |pid| format!("{identity}-{pid}"))
    } else {
        identity
    };
    (key, label)
}

// Pulse may only create the first sink-input when playback begins.
fn running_audio_apps() -> impl Iterator<Item = String> {
    // SAFETY: geteuid has no parameters and just reads the process credentials.
    let uid = unsafe { libc::geteuid() };
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(move |entry| {
            use std::os::unix::fs::MetadataExt;
            entry.file_name().to_str()?.parse::<u32>().ok()?;
            if entry.metadata().ok()?.uid() != uid {
                return None;
            }
            let name = fs::read_to_string(entry.path().join("comm")).ok()?;
            let key = clean_binary(name.trim());
            matches!(
                key.as_str(),
                "zen" | "zen-browser" | "firefox" | "chromium" | "chrome" | "brave" | "spotify"
            )
            .then(|| canonical_binary(&key).to_owned())
        })
}

fn canonical_binary(binary: &str) -> &str {
    match binary {
        "zen-browser" => "zen",
        name => name,
    }
}

fn clean_binary(binary: &str) -> String {
    let binary = Path::new(binary)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    canonical_binary(
        binary
            .strip_suffix(".exe")
            .or_else(|| binary.strip_suffix("-bin"))
            .unwrap_or(&binary),
    )
    .to_owned()
}

fn generic_stream_name(name: &str) -> bool {
    matches!(
        name.trim().to_lowercase().as_str(),
        "webrtc voiceengine"
            | "browser audio output"
            | "default audio output"
            | "audio output"
            | "audio stream"
            | "unknown"
    )
}

fn pretty_application_name(binary: &str) -> String {
    match binary {
        "discord" => "Discord".into(),
        "discordcanary" => "Discord Canary".into(),
        "discordptb" => "Discord PTB".into(),
        "zen" | "zen-browser" => "Zen".into(),
        "firefox" => "Firefox".into(),
        "chromium" => "Chromium".into(),
        "chrome" | "google-chrome" | "google-chrome-stable" => "Google Chrome".into(),
        "brave" | "brave-browser" => "Brave".into(),
        "spotify" => "Spotify".into(),
        "steamwebhelper" => "Steam".into(),
        name => {
            let mut title = name.replace(['-', '_'], " ");
            if let Some(first) = title.get_mut(..1) {
                first.make_ascii_uppercase();
            }
            title
        }
    }
}

fn find_application_icon(icon_name: Option<&str>, key: &str, label: &str) -> Option<PathBuf> {
    let mut names = Vec::new();
    for name in [icon_name, Some(key), Some(label)] {
        let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) else {
            continue;
        };
        let path = Path::new(name);
        if path.is_absolute() && path.is_file() {
            return Some(path.to_path_buf());
        }
        let name = if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png") || ext.eq_ignore_ascii_case("svg"))
        {
            path.file_stem()?.to_string_lossy().to_lowercase()
        } else {
            path.file_name()?.to_string_lossy().to_lowercase()
        };
        if !names.contains(&name) {
            names.push(name);
        }
    }
    for alias in match key {
        "zen" => &["app.zen_browser.zen", "zen-browser", "zen-browser-bin"][..],
        "spotify" => &["com.spotify.client", "spotify-client"][..],
        _ => &[],
    } {
        names.push((*alias).to_owned());
    }
    let catalog = icon_catalog();
    names
        .into_iter()
        .find_map(|name| catalog.get(&name).cloned())
}

fn icon_roots() -> Vec<PathBuf> {
    let mut data = Vec::new();
    if let Some(path) = env::var_os("XDG_DATA_HOME") {
        data.push(PathBuf::from(path));
    } else if let Some(home) = env::var_os("HOME") {
        data.push(PathBuf::from(home).join(".local/share"));
    }
    for path in env::var_os("XDG_DATA_DIRS")
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into())
        .to_string_lossy()
        .split(':')
        .filter(|path| !path.is_empty())
    {
        data.push(PathBuf::from(path));
    }
    if let Some(home) = env::var_os("HOME") {
        data.push(PathBuf::from(home).join(".local/share/flatpak/exports/share"));
    }
    data.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    let mut roots = Vec::new();
    for path in data {
        for child in ["pixmaps", "icons"] {
            let root = path.join(child);
            if root.is_dir() && !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

fn icon_catalog() -> &'static HashMap<String, PathBuf> {
    static CATALOG: OnceLock<HashMap<String, PathBuf>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut catalog = HashMap::new();
        for root in icon_roots() {
            if root.file_name().is_some_and(|name| name == "pixmaps") {
                index_icon_directory(&root, &mut catalog);
                continue;
            }
            // Freedesktop icon themes use icons/THEME/SIZE/apps. Walking only
            // those small leaf directories avoids recursively scanning every
            // cursor, MIME and symbolic icon once for every audio stream.
            let Ok(themes) = fs::read_dir(&root) else {
                continue;
            };
            for theme in themes
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
            {
                let Ok(sizes) = fs::read_dir(theme) else {
                    continue;
                };
                for size in sizes
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir())
                {
                    for context in ["apps", "applications"] {
                        index_icon_directory(&size.join(context), &mut catalog);
                    }
                }
            }
        }
        catalog
    })
}

fn index_icon_directory(directory: &Path, catalog: &mut HashMap<String, PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if !path.is_file()
            || !path.extension().is_some_and(|extension| {
                extension.eq_ignore_ascii_case("png") || extension.eq_ignore_ascii_case("svg")
            })
        {
            continue;
        }
        if let Some(stem) = path.file_stem() {
            catalog
                .entry(stem.to_string_lossy().to_lowercase())
                .or_insert(path);
        }
    }
}

pub(super) fn pipeline(source: &Source) -> Result<String> {
    Ok(match source {
        Source::System { .. } => {
            require("pulsesrc")?;
            "pulsesrc name=capture_audio client-name=Janjinha device=@DEFAULT_MONITOR@ buffer-time=30000 latency-time=10000".into()
        }
        Source::Applications(apps) => {
            require("appsrc")?;
            require("audiotestsrc")?;
            require("audiomixer")?;
            ensure!(!apps.is_empty(), "Selecione pelo menos um aplicativo.");
            let branches = (0..apps.len())
                .map(|index| format!(
                    "appsrc name=capture_audio_{index} is-live=true format=time do-timestamp=true max-bytes=38400 leaky-type=downstream caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 ! queue max-size-buffers=4 leaky=downstream ! capture_audio."
                ))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "audiotestsrc name=capture_audio_clock is-live=true wave=silence samplesperbuffer=960 ! audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2 ! queue max-size-buffers=4 leaky=downstream ! capture_audio. {branches} audiomixer name=capture_audio ignore-inactive-pads=true latency=10000000"
            )
        }
    })
}

pub(super) fn pipeline_candidates(source: &Source) -> Result<Vec<(String, &'static str)>> {
    Ok(vec![(pipeline(source)?, source.label())])
}

pub struct AppCapture {
    stop: Arc<AtomicBool>,
    workers: Vec<JoinHandle<()>>,
}

impl AppCapture {
    pub fn start(
        source: &Source,
        pipeline: &gst::Pipeline,
        log: Diagnostics,
    ) -> Result<Option<Self>> {
        let Source::Applications(apps) = source else {
            return Ok(None);
        };
        log.info(
            "áudio",
            format_args!(
                "Captura isolada iniciando · {} aplicativo(s) · {}",
                apps.len(),
                apps.iter()
                    .map(|app| app.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
        let mut capture = Self {
            stop: Arc::new(AtomicBool::new(false)),
            workers: Vec::with_capacity(apps.len()),
        };
        for (index, app) in apps.iter().enumerate() {
            let source = pipeline
                .by_name(&format!("capture_audio_{index}"))
                .and_downcast::<gst_app::AppSrc>()
                .context("Entrada de áudio do aplicativo indisponível.")?;
            let target = app.target.clone();
            let label = app.label.clone();
            let stop = capture.stop.clone();
            let log = log.clone();
            capture.workers.push(
                thread::Builder::new()
                    .name(format!("janjinha-pulse-{index}"))
                    .spawn(move || record(&target, &label, &source, &stop, &log))?,
            );
        }
        Ok(Some(capture))
    }
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

struct Pulse {
    context: context::Context,
    loop_: Mainloop,
}

struct Query<T> {
    values: RefCell<Vec<T>>,
    complete: Cell<Option<bool>>,
}

impl<T> Query<T> {
    fn read<I>(&self, item: ListResult<I>, convert: impl FnOnce(I) -> T) {
        match item {
            ListResult::Item(item) => self.values.borrow_mut().push(convert(item)),
            ListResult::End => self.complete.set(Some(true)),
            ListResult::Error => self.complete.set(Some(false)),
        }
    }
}

impl Pulse {
    fn connect(stop: &AtomicBool) -> Result<Self> {
        let loop_ = Mainloop::new().context("Falha ao iniciar o cliente de áudio.")?;
        let mut context = context::Context::new(&loop_, "Janjinha")
            .context("Falha ao criar a conexão de áudio.")?;
        context
            .connect(None, FlagSet::NOAUTOSPAWN, None)
            .context("Não foi possível acessar o PulseAudio ou PipeWire-Pulse.")?;
        let mut pulse = Self { context, loop_ };
        pulse.wait(
            stop,
            "O servidor de áudio demorou para responder.",
            |context| context.get_state() == context::State::Ready,
        )?;
        Ok(pulse)
    }

    fn iterate(&mut self) -> Result<()> {
        ensure!(
            matches!(self.loop_.iterate(false), IterateResult::Success(_)),
            "Falha ao processar eventos do servidor de áudio."
        );
        if matches!(
            self.context.get_state(),
            context::State::Failed | context::State::Terminated
        ) {
            bail!(
                "Conexão com o servidor de áudio encerrada ({})",
                self.context.errno()
            );
        }
        Ok(())
    }

    fn wait(
        &mut self,
        stop: &AtomicBool,
        timeout: &str,
        ready: impl Fn(&context::Context) -> bool,
    ) -> Result<()> {
        let deadline = Instant::now() + PULSE_TIMEOUT;
        while !ready(&self.context) {
            ensure!(!stop.load(Relaxed), "Captura de áudio cancelada.");
            ensure!(Instant::now() < deadline, "{timeout}");
            self.iterate()?;
            thread::sleep(Duration::from_millis(4));
        }
        Ok(())
    }

    fn query<T: 'static, O>(
        &mut self,
        stop: &AtomicBool,
        request: impl FnOnce(&context::Context, Rc<Query<T>>) -> O,
    ) -> Result<Vec<T>> {
        let result = Rc::new(Query {
            values: RefCell::default(),
            complete: Cell::new(None),
        });
        let _operation = request(&self.context, result.clone());
        self.wait(
            stop,
            "O servidor de áudio não retornou a lista de fontes.",
            |_| result.complete.get().is_some(),
        )?;
        ensure!(
            result.complete.get() == Some(true),
            "Fonte de áudio indisponível. Atualize a lista de aplicativos."
        );
        Ok(result.values.take())
    }
}

fn record(
    target: &Target,
    label: &str,
    source: &gst_app::AppSrc,
    stop: &AtomicBool,
    log: &Diagnostics,
) {
    let mut waiting = false;
    let mut received_audio = false;
    while !stop.load(Relaxed) {
        let result = record_once(
            target,
            label,
            source,
            stop,
            &mut waiting,
            &mut received_audio,
            log,
        );
        if stop.load(Relaxed) {
            return;
        }
        if !waiting {
            match result {
                Ok(()) => log.info(
                    "áudio",
                    format_args!("{label} sem fluxo ativo · aguardando reprodução"),
                ),
                Err(error) => log.warn(
                    "áudio",
                    format_args!("{label} · aguardando reconexão do áudio · {error:#}"),
                ),
            }
            waiting = true;
        }
        for _ in 0..10 {
            if stop.load(Relaxed) || push(source, vec![0; FRAGMENT as usize * 2]).is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn record_once(
    target: &Target,
    label: &str,
    source: &gst_app::AppSrc,
    stop: &AtomicBool,
    waiting: &mut bool,
    received_audio: &mut bool,
    log: &Diagnostics,
) -> Result<()> {
    let mut pulse = Pulse::connect(stop)?;
    let current = pulse.query(stop, |context, result| {
        context.introspect().get_sink_input_info_list(move |item| {
            result.read(item, |input| {
                let (key, _, _) = sink_input_identity(input);
                (
                    key,
                    SinkInput {
                        index: input.index,
                        sink: input.sink,
                    },
                    (!input.corked, !input.mute, input.index),
                )
            })
        })
    })?;
    let Some((_, stream_target, _)) = current
        .into_iter()
        .filter(|(key, _, _)| key == &target.key)
        .max_by_key(|(_, _, score)| *score)
    else {
        return Ok(());
    };
    let removed = Rc::new(Cell::new(false));
    let changed = removed.clone();
    let index = stream_target.index;
    pulse
        .context
        .set_subscribe_callback(Some(Box::new(move |facility, operation, id| {
            if facility == Some(Facility::SinkInput)
                && operation == Some(Operation::Removed)
                && id == index
            {
                changed.set(true);
            }
        })));
    let subscribed = Rc::new(Cell::new(None));
    let confirmed = subscribed.clone();
    let _operation = pulse
        .context
        .subscribe(InterestMaskSet::SINK_INPUT, move |ok| {
            confirmed.set(Some(ok))
        });
    pulse.wait(
        stop,
        "O servidor de áudio não confirmou o monitoramento do aplicativo.",
        |_| subscribed.get().is_some(),
    )?;
    ensure!(
        subscribed.get() == Some(true),
        "O servidor de áudio recusou o monitoramento do aplicativo."
    );

    let sink = stream_target.sink;
    let monitor = pulse
        .query(stop, |context, result| {
            context
                .introspect()
                .get_sink_info_by_index(sink, move |item| {
                    result.read(item, |info| {
                        info.monitor_source_name.as_deref().map(str::to_owned)
                    })
                })
        })?
        .into_iter()
        .flatten()
        .next()
        .context("A saída do aplicativo não fornece um monitor de áudio.")?;

    let spec = Spec {
        format: Format::S16le,
        channels: 2,
        rate: 48_000,
    };
    let mut props = Proplist::new().context("Falha ao configurar o monitor de áudio.")?;
    let _ = props.set_str("node.dont-fallback", "true");
    let mut stream = Stream::new_with_proplist(
        &mut pulse.context,
        "Áudio do aplicativo",
        &spec,
        None,
        &mut props,
    )
    .context("Não foi possível abrir o monitor do aplicativo.")?;
    stream
        .set_monitor_stream(index)
        .context("O servidor não oferece captura isolada deste fluxo.")?;
    let attrs = BufferAttr {
        maxlength: FRAGMENT * 12,
        fragsize: FRAGMENT,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
    };
    stream
        .connect_record(
            Some(&monitor),
            Some(&attrs),
            stream::FlagSet::DONT_MOVE | stream::FlagSet::ADJUST_LATENCY,
        )
        .context("Não foi possível iniciar a captura isolada de áudio.")?;
    pulse.wait(
        stop,
        "O aplicativo não entregou uma conexão de áudio a tempo.",
        |_| {
            matches!(
                stream.get_state(),
                stream::State::Ready | stream::State::Failed | stream::State::Terminated
            )
        },
    )?;
    ensure!(
        stream.get_state() == stream::State::Ready && !removed.get(),
        "O monitor do aplicativo não está disponível. Atualize a lista de fontes."
    );
    log.info(
        "áudio",
        format_args!(
            "{label} · monitor conectado · fluxo={index} · saída={sink} · fonte={monitor}"
        ),
    );
    *waiting = false;

    let mut last_buffer = Instant::now();
    let connected_at = Instant::now();
    let mut reported_silence = false;
    while !stop.load(Relaxed) {
        pulse.iterate()?;
        if removed.get() || stream.get_state() != stream::State::Ready {
            return Ok(());
        }
        match stream
            .peek()
            .context("Falha ao ler o monitor do aplicativo.")?
        {
            PeekResult::Data(data) => {
                if !*received_audio {
                    log.info(
                        "áudio",
                        format_args!(
                            "{label} · primeiras amostras recebidas · {} bytes",
                            data.len()
                        ),
                    );
                    *received_audio = true;
                }
                push(source, data.to_vec())?;
            }
            PeekResult::Hole(bytes) => push(source, vec![0; bytes])?,
            PeekResult::Empty => {
                if !reported_silence && connected_at.elapsed() >= Duration::from_secs(1) {
                    log.info(
                        "áudio",
                        format_args!(
                            "{label} · monitor conectado, ainda sem amostras reais · mantendo silêncio até a reprodução"
                        ),
                    );
                    reported_silence = true;
                }
                if last_buffer.elapsed() >= Duration::from_millis(20) {
                    push(source, vec![0; FRAGMENT as usize * 2])?;
                    last_buffer = Instant::now();
                }
                thread::sleep(Duration::from_millis(4));
                continue;
            }
        }
        last_buffer = Instant::now();
        stream
            .discard()
            .context("Falha ao liberar o áudio do aplicativo.")?;
    }
    Ok(())
}

fn push(source: &gst_app::AppSrc, samples: Vec<u8>) -> Result<()> {
    let duration = gst::ClockTime::from_nseconds(
        samples.len() as u64 * 1_000_000_000 / u64::from(BYTES_PER_SECOND),
    );
    let mut buffer = gst::Buffer::from_mut_slice(samples);
    buffer.get_mut().unwrap().set_duration(duration);
    source
        .push_buffer(buffer)
        .context("A entrada de áudio do aplicativo foi encerrada.")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_audio_starts_silently_and_mixes_later_samples() -> Result<()> {
        gst::init()?;
        let source = Source::Applications(vec![App {
            label: "Aplicativo de teste".into(),
            key: "janjinha-test-no-audio-stream".into(),
            icon: None,
            target: Target {
                key: "janjinha-test-no-audio-stream".into(),
            },
        }]);
        let description = format!("{} ! appsink name=output sync=false", pipeline(&source)?);
        let pipeline = gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("Pipeline de teste inválido"))?;
        let output = pipeline
            .by_name("output")
            .and_downcast::<gst_app::AppSink>()
            .context("Saída de teste ausente")?;
        let input = pipeline
            .by_name("capture_audio_0")
            .and_downcast::<gst_app::AppSrc>()
            .context("Entrada de teste ausente")?;
        pipeline.set_state(gst::State::Playing)?;
        let exercise = || -> Result<()> {
            let capture = AppCapture::start(&source, &pipeline, Diagnostics::default())?;
            let sample = output
                .try_pull_sample(gst::ClockTime::from_seconds(2))
                .context("O mixer esperou pelo primeiro áudio do aplicativo")?;
            let buffer = sample.buffer().context("Amostra de silêncio ausente")?;
            let data = buffer.map_readable()?;
            ensure!(
                !data.is_empty() && data.as_slice().iter().all(|&byte| byte == 0),
                "O mixer deveria iniciar em silêncio"
            );
            drop(capture);

            // Model the first buffers when the application begins playback.
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                push(&input, vec![10; FRAGMENT as usize * 2])?;
                let sample = output.try_pull_sample(gst::ClockTime::from_mseconds(30));
                if let Some(buffer) = sample.as_ref().and_then(|sample| sample.buffer())
                    && buffer
                        .map_readable()?
                        .as_slice()
                        .iter()
                        .any(|&byte| byte != 0)
                {
                    return Ok(());
                }
            }
            bail!("O mixer não incorporou o áudio após o início da transmissão.")
        };
        let result = exercise();
        pipeline.set_state(gst::State::Null)?;
        result?;
        Ok(())
    }

    #[test]
    fn browser_streams_share_one_application_identity() {
        let browser = application_identity(
            Some("Browser Audio output"),
            Some("zen-bin"),
            Some("100"),
            None,
        );
        let tab = application_identity(Some("Zen"), Some("zen-bin"), Some("200"), None);
        assert_eq!(browser, ("zen".into(), "Zen".into()));
        assert_eq!(tab, ("zen".into(), "Zen".into()));
        assert_eq!(
            application_identity(None, Some("zen-browser"), None, None),
            tab
        );
    }

    #[test]
    fn discord_voice_engine_uses_the_process_name() {
        assert_eq!(
            application_identity(
                Some("WEBRTC VoiceEngine"),
                Some("Discord"),
                Some("321"),
                None,
            ),
            ("discord".into(), "Discord".into())
        );
    }
}
