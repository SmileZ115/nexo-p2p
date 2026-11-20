use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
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
    index: u32,
    sink: u32,
    client: Option<u32>,
    process: Option<String>,
}

impl From<&SinkInputInfo<'_>> for Target {
    fn from(input: &SinkInputInfo<'_>) -> Self {
        Self {
            index: input.index,
            sink: input.sink,
            client: input.client,
            process: input.proplist.get_str(properties::APPLICATION_PROCESS_ID),
        }
    }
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
    pulse.query(&stop, |context, result| {
        context.introspect().get_sink_input_info_list(move |item| {
            result.read(item, |input| {
                let app = input
                    .proplist
                    .get_str(properties::APPLICATION_NAME)
                    .or_else(|| {
                        input
                            .proplist
                            .get_str(properties::APPLICATION_PROCESS_BINARY)
                    })
                    .or_else(|| input.name.as_deref().map(str::to_owned))
                    .unwrap_or_else(|| "Aplicativo".into());
                App {
                    label: format!("{app} · fluxo {}", input.index),
                    target: Target::from(input),
                }
            })
        })
    })
}

pub(super) fn pipeline(source: &Source) -> Result<String> {
    Ok(match source {
        Source::System => {
            require("pulsesrc")?;
            "pulsesrc name=capture_audio client-name=Janjinha device=@DEFAULT_MONITOR@ buffer-time=30000 latency-time=10000".into()
        }
        Source::Application(_) => {
            require("appsrc")?;
            "appsrc name=capture_audio is-live=true format=time do-timestamp=true max-bytes=19200 leaky-type=downstream caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2".into()
        }
    })
}

pub struct AppCapture {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl AppCapture {
    pub fn start(
        source: &Source,
        pipeline: &gst::Pipeline,
        log: Diagnostics,
    ) -> Result<Option<Self>> {
        let Source::Application(app) = source else {
            return Ok(None);
        };
        let source = pipeline
            .by_name("capture_audio")
            .and_downcast::<gst_app::AppSrc>()
            .context("Entrada de áudio do aplicativo indisponível.")?;
        let target = app.target.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let (send, receive) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("janjinha-pulse".into())
            .spawn(move || {
                let result = record(&target, &source, &worker_stop, &send);
                if let Err(error) = result {
                    let message = format!("{error:#}");
                    let _ = send.try_send(Err(message.clone()));
                    if !worker_stop.load(Relaxed) {
                        log.warn("áudio", &message);
                        let _ = source.post_message(
                            gst::message::Error::builder(gst::ResourceError::Read, &message)
                                .src(&source)
                                .build(),
                        );
                    }
                }
            })?;
        let capture = Self {
            stop,
            worker: Some(worker),
        };
        receive
            .recv_timeout(PULSE_TIMEOUT * 4)
            .context("O servidor de áudio demorou para iniciar o monitor do aplicativo.")?
            .map_err(anyhow::Error::msg)?;
        Ok(Some(capture))
    }
}

impl Drop for AppCapture {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(worker) = self.worker.take() {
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
    source: &gst_app::AppSrc,
    stop: &AtomicBool,
    ready: &mpsc::SyncSender<Result<(), String>>,
) -> Result<()> {
    let mut pulse = Pulse::connect(stop)?;
    let removed = Rc::new(Cell::new(false));
    let changed = removed.clone();
    let index = target.index;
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

    let current = pulse.query(stop, |context, result| {
        context
            .introspect()
            .get_sink_input_info(index, move |item| result.read(item, Target::from))
    })?;
    ensure!(
        current.first() == Some(target) && !removed.get(),
        "O fluxo de áudio mudou. Atualize a lista e selecione o aplicativo novamente."
    );
    let sink = target.sink;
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
    ready.send(Ok(()))?;

    let mut last_buffer = Instant::now();
    while !stop.load(Relaxed) {
        pulse.iterate()?;
        ensure!(
            !removed.get() && stream.get_state() == stream::State::Ready,
            "O fluxo de áudio do aplicativo terminou. Selecione a fonte novamente."
        );
        match stream
            .peek()
            .context("Falha ao ler o monitor do aplicativo.")?
        {
            PeekResult::Data(data) => push(source, data.to_vec())?,
            PeekResult::Hole(bytes) => push(source, vec![0; bytes])?,
            PeekResult::Empty => {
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
