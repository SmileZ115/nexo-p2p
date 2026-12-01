#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};

use crate::{
    camera,
    diagnostics::Diagnostics,
    display::{Display, Target},
    media::Preset,
};

pub struct Capture {
    pub display: Display,
    pub camera: Option<Arc<camera::Feed>>,
    camera_device: Option<gst::Device>,
    #[cfg(windows)]
    pub scap: Option<Arc<ScapFeed>>,
    #[cfg(target_os = "linux")]
    portal: Option<Portal>,
}

pub struct CaptureSource {
    display: Display,
    camera: Option<Arc<camera::Feed>>,
    #[cfg(target_os = "linux")]
    portal: Option<(Arc<PortalSession>, u32)>,
}

impl CaptureSource {
    pub async fn reopen(self) -> Result<Capture> {
        let capture = Capture {
            display: self.display,
            camera: self.camera,
            camera_device: None,
            #[cfg(windows)]
            scap: None,
            #[cfg(target_os = "linux")]
            portal: match self.portal {
                Some((session, node_id)) => {
                    let fd = session.open_remote().await?;
                    Some(Portal {
                        session,
                        fd,
                        node_id,
                    })
                }
                None => None,
            },
        };
        Ok(capture)
    }
}

impl Capture {
    pub fn source(&self) -> CaptureSource {
        CaptureSource {
            display: self.display.clone(),
            camera: self.camera.clone(),
            #[cfg(target_os = "linux")]
            portal: self
                .portal
                .as_ref()
                .map(|portal| (portal.session.clone(), portal.node_id)),
        }
    }

    pub async fn prepare(
        display: Display,
        kind: Option<crate::display::Kind>,
        log: &Diagnostics,
    ) -> Result<Self> {
        #[cfg(not(target_os = "linux"))]
        let _ = kind;
        let mut capture = Self {
            display,
            camera: None,
            camera_device: None,
            #[cfg(windows)]
            scap: None,
            #[cfg(target_os = "linux")]
            portal: None,
        };
        match capture.display.target {
            Target::Test => {}
            Target::Camera { key } => {
                for component in ["videorate", "videoconvertscale", "appsrc", "appsink"] {
                    require(component)?;
                }
                capture.camera_device = Some(
                    tokio::task::spawn_blocking(move || {
                        camera::devices()
                            .into_iter()
                            .find(|(id, _)| *id == key)
                            .map(|(_, device)| device)
                    })
                    .await?
                    .context("Webcam indisponível. Atualize a lista de fontes.")?,
                );
                log.info("captura", "Preparando a fonte da webcam.");
            }
            #[cfg(windows)]
            Target::Windows { .. } => {
                for component in ["d3d11screencapturesrc", "d3d11convert", "d3d11download"] {
                    require(component)?;
                }
            }
            #[cfg(target_os = "linux")]
            Target::X11 { .. } | Target::X11Window { .. } => {
                require("ximagesrc")?;
            }
            #[cfg(target_os = "linux")]
            Target::Wayland => {
                require("pipewiresrc")?;
                log.info("portal", "Solicitando uma fonte pelo seletor do sistema.");
                let (portal, size) = Portal::open(kind, log).await?;
                if let Some((width, height)) = size {
                    capture.display.width = width;
                    capture.display.height = height;
                }
                capture.portal = Some(portal);
            }
        }
        Ok(capture)
    }

    pub fn start_camera(&mut self, profile: Preset, effects: camera::Effects) -> Result<()> {
        if let Some(device) = self.camera_device.take() {
            self.camera = Some(Arc::new(camera::Feed::open(device, profile, effects)?));
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn start_scap(&mut self, fps: u32, log: &Diagnostics) {
        if let Target::Windows { handle, window } = self.display.target {
            if self.scap.is_none() && scap::is_supported() && scap::has_permission() {
                match ScapFeed::open(handle, window, fps) {
                    Ok(feed) => {
                        self.scap = Some(Arc::new(feed));
                        log.info("captura", "Captura Windows iniciada via scap (WGC).");
                    }
                    Err(err) => {
                        log.warn("captura", format_args!("scap indisponível ({err:#}); usando d3d11screencapturesrc."));
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn linux_video(&self) -> Result<String> {
        match self.display.target {
            Target::X11 { x, y } => Ok(format!(
                "ximagesrc show-pointer=true use-damage=true startx={x} starty={y} endx={} endy={}",
                x + self.display.width - 1,
                y + self.display.height - 1,
            )),
            Target::X11Window { xid } => Ok(format!(
                "ximagesrc xid={xid} show-pointer=true use-damage=true"
            )),
            Target::Wayland => {
                let portal = self
                    .portal
                    .as_ref()
                    .context("A sessão de captura do Wayland terminou.")?;
                // KWin offers 2–4 buffers. Keep the minimum below that range
                // and return buffers promptly by copying captured frames.
                Ok(format!(
                    "pipewiresrc fd={} path={} client-name=Janjinha do-timestamp=true always-copy=true min-buffers=1 keepalive-time=1000",
                    portal.fd.as_raw_fd(),
                    portal.node_id,
                ))
            }
            Target::Test | Target::Camera { .. } => {
                unreachable!("Expected a desktop capture source")
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn refresh_remote(&mut self) -> Result<()> {
        if let Some(portal) = &mut self.portal {
            portal.fd = portal
                .session
                .runtime
                .block_on(portal.session.open_remote())?;
        }
        Ok(())
    }
}

pub fn require(component: &str) -> Result<()> {
    ensure!(
        gst::ElementFactory::find(component).is_some(),
        "Componente GStreamer indisponível: {component}. Veja os requisitos para sua sessão gráfica no README."
    );
    Ok(())
}

#[cfg(windows)]
pub struct ScapFeed {
    target: scap::Target,
    fps: u32,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(windows)]
impl ScapFeed {
    pub fn open(handle: usize, window: bool, fps: u32) -> Result<Self> {
        let targets = scap::get_all_targets();
        let target = targets
            .into_iter()
            .find(|item| match (item, window) {
                (scap::Target::Window(w), true) => w.raw_handle.0 as usize == handle,
                (scap::Target::Display(d), false) => d.raw_handle.0 as usize == handle,
                _ => false,
            })
            .context("Alvo não encontrado no scap.")?;
        Ok(Self {
            target,
            fps: fps.clamp(1, 120),
            stop: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        })
    }

    pub fn subscribe(&self, source: &gst_app::AppSrc) -> Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        let options = scap::capturer::Options {
            fps: self.fps,
            show_cursor: true,
            target: Some(self.target.clone()),
            output_type: scap::frame::FrameType::BGRAFrame,
            ..Default::default()
        };
        let mut capturer = scap::capturer::Capturer::build(options)
            .map_err(|err| anyhow::anyhow!("Falha ao iniciar scap: {err}"))?;
        let stop = self.stop.clone();
        let src = source.clone();
        let fps = self.fps as i32;
        std::thread::Builder::new()
            .name("janjinha-scap".into())
            .spawn(move || {
                capturer.start_capture();
                let mut current_dims = (0i32, 0i32);
                while !stop.load(Relaxed) {
                    let Ok(frame) = capturer.get_next_frame() else {
                        break;
                    };
                    if let scap::frame::Frame::Video(scap::frame::VideoFrame::BGRA(bgra)) = frame {
                        if bgra.width <= 0 || bgra.height <= 0 {
                            continue;
                        }
                        if (bgra.width, bgra.height) != current_dims {
                            current_dims = (bgra.width, bgra.height);
                            let caps = gst::Caps::builder("video/x-raw")
                                .field("format", "BGRA")
                                .field("width", bgra.width)
                                .field("height", bgra.height)
                                .field("framerate", gst::Fraction::new(fps, 1))
                                .build();
                            src.set_caps(Some(&caps));
                        }
                        let buffer = gst::Buffer::from_mut_slice(bgra.data);
                        if src.push_buffer(buffer).is_err() {
                            break;
                        }
                    }
                }
                capturer.stop_capture();
            })?;
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for ScapFeed {
    fn drop(&mut self) {
        self.stop
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(target_os = "linux")]
struct PortalSession {
    session:
        Option<ashpd::desktop::Session<'static, ashpd::desktop::screencast::Screencast<'static>>>,
    runtime: tokio::runtime::Handle,
    proxy: ashpd::desktop::screencast::Screencast<'static>,
}

#[cfg(target_os = "linux")]
impl PortalSession {
    async fn open_remote(&self) -> Result<OwnedFd> {
        self.proxy
            .open_pipe_wire_remote(self.session.as_ref().unwrap())
            .await
            .context("Não foi possível abrir a fonte PipeWire.")
    }
}

#[cfg(target_os = "linux")]
impl Drop for PortalSession {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            self.runtime.spawn(async move {
                let _ = session.close().await;
            });
        }
    }
}

#[cfg(target_os = "linux")]
struct Portal {
    session: Arc<PortalSession>,
    fd: OwnedFd,
    node_id: u32,
}

#[cfg(target_os = "linux")]
impl Portal {
    async fn open(
        kind: Option<crate::display::Kind>,
        log: &Diagnostics,
    ) -> Result<(Self, Option<(u32, u32)>)> {
        use ashpd::desktop::{
            PersistMode, ResponseError,
            screencast::{CursorMode, Screencast, SourceType},
        };

        let screencast = Screencast::new().await.context(
            "Portal de captura indisponível. Verifique o xdg-desktop-portal e o backend do seu ambiente gráfico."
        )?;
        let guard = PortalSession {
            session: Some(
                screencast
                    .create_session()
                    .await
                    .context("Falha ao abrir a sessão de captura do Wayland.")?,
            ),
            runtime: tokio::runtime::Handle::current(),
            proxy: screencast,
        };
        let screencast = &guard.proxy;
        let session = guard.session.as_ref().unwrap();
        let modes = screencast
            .available_cursor_modes()
            .await
            .unwrap_or_default();
        let cursor = if modes.contains(CursorMode::Embedded) {
            CursorMode::Embedded
        } else {
            CursorMode::Hidden
        };
        let available = screencast
            .available_source_types()
            .await
            .unwrap_or_else(|_| SourceType::Monitor.into());
        let requested = match kind {
            Some(crate::display::Kind::Screen) => SourceType::Monitor.into(),
            Some(crate::display::Kind::Window) => SourceType::Window.into(),
            _ => SourceType::Monitor | SourceType::Window,
        };
        let sources = available & requested;
        let version = screencast.get_property::<u32>("version").await;
        log.info(
            "portal",
            format_args!(
                "ScreenCast v{} · fontes disponíveis={available:?} · solicitadas={requested:?} · cursor={cursor:?}",
                version.map_or_else(|_| "indisponível".into(), |value| value.to_string()),
            ),
        );
        ensure!(
            !sources.is_empty(),
            "O portal do Wayland não oferece o tipo de captura selecionado."
        );
        let selection_error = |error| match error {
            ashpd::Error::Response(ResponseError::Cancelled) => {
                anyhow::anyhow!("Seleção de captura cancelada.")
            }
            _ => anyhow::anyhow!("O portal Wayland não conseguiu iniciar a captura · {error}"),
        };
        screencast
            .select_sources(session, cursor, sources, false, None, PersistMode::DoNot)
            .await
            .context("Falha ao configurar a seleção da fonte de vídeo.")?
            .response()
            .map_err(selection_error)?;
        let request = screencast
            .start(session, None)
            .await
            .context("Falha ao abrir o seletor do sistema.")?;
        let selected = request.response().map_err(selection_error)?;
        let stream = selected
            .streams()
            .first()
            .context("Nenhuma fonte de vídeo foi selecionada.")?;
        let size = stream
            .size()
            .and_then(|(w, h)| (w > 1 && h > 1).then_some((w as u32, h as u32)));
        let node_id = stream.pipe_wire_node_id();
        let fd = screencast
            .open_pipe_wire_remote(session)
            .await
            .context("O portal não conseguiu abrir o PipeWire para a fonte selecionada.")?;
        log.info(
            "portal",
            format_args!(
                "Fonte selecionada · tipo={:?} · tamanho anunciado={} · nó PipeWire={node_id}",
                stream.source_type(),
                size.map_or_else(|| "indisponível".into(), |(w, h)| format!("{w}×{h}")),
            ),
        );
        Ok((
            Self {
                session: Arc::new(guard),
                fd,
                node_id,
            },
            size,
        ))
    }
}
