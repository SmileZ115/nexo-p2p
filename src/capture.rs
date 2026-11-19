#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};

#[cfg(target_os = "linux")]
use anyhow::Context;
use anyhow::{Result, ensure};

use crate::{
    diagnostics::Diagnostics,
    display::{Display, Target},
};

pub struct Capture {
    pub display: Display,
    #[cfg(target_os = "linux")]
    portal: Option<Portal>,
}

impl Capture {
    pub async fn prepare(display: Display, log: &Diagnostics) -> Result<Self> {
        let capture = Self {
            display,
            #[cfg(target_os = "linux")]
            portal: None,
        };
        #[cfg(target_os = "linux")]
        let mut capture = capture;
        match capture.display.target {
            Target::Test => {}
            #[cfg(windows)]
            Target::Windows { .. } => {
                for component in [
                    "d3d11screencapturesrc",
                    "d3d11convert",
                    "d3d11download",
                    Self::windows_audio(),
                ] {
                    require(component)?;
                }
            }
            #[cfg(target_os = "linux")]
            Target::X11 { .. } => {
                require("ximagesrc")?;
                require("pulsesrc")?;
            }
            #[cfg(target_os = "linux")]
            Target::Wayland => {
                require("pipewiresrc")?;
                require("pulsesrc")?;
                log.info("portal", "Solicitando uma tela pelo seletor do sistema.");
                let (portal, size) = Portal::open().await?;
                if let Some((width, height)) = size {
                    capture.display.width = width;
                    capture.display.height = height;
                }
                capture.portal = Some(portal);
                log.info("portal", "Tela selecionada. Acesso ao PipeWire concedido.");
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = log;
        Ok(capture)
    }

    #[cfg(target_os = "linux")]
    pub fn linux_video(&self) -> Result<String> {
        match self.display.target {
            Target::X11 { x, y } => Ok(format!(
                "ximagesrc show-pointer=true use-damage=true startx={x} starty={y} endx={} endy={}",
                x + self.display.width - 1,
                y + self.display.height - 1,
            )),
            Target::Wayland => {
                let portal = self
                    .portal
                    .as_ref()
                    .context("A sessão de captura do Wayland terminou.")?;
                Ok(format!(
                    "pipewiresrc fd={} path={} do-timestamp=true keepalive-time=1000",
                    portal.fd.as_raw_fd(),
                    portal.node_id,
                ))
            }
            Target::Test => unreachable!("The test pattern does not use a desktop capture source"),
        }
    }

    #[cfg(windows)]
    pub fn windows_audio() -> &'static str {
        if gst::ElementFactory::find("wasapi2src").is_some() {
            "wasapi2src"
        } else {
            "wasapisrc"
        }
    }
}

pub fn require(component: &str) -> Result<()> {
    ensure!(
        gst::ElementFactory::find(component).is_some(),
        "Componente GStreamer indisponível: {component}. Veja os requisitos para sua sessão gráfica no README."
    );
    Ok(())
}

#[cfg(target_os = "linux")]
struct PortalSession {
    session:
        Option<ashpd::desktop::Session<'static, ashpd::desktop::screencast::Screencast<'static>>>,
    runtime: tokio::runtime::Handle,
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
    _session: PortalSession,
    fd: OwnedFd,
    node_id: u32,
}

#[cfg(target_os = "linux")]
impl Portal {
    async fn open() -> Result<(Self, Option<(u32, u32)>)> {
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
        };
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
        screencast
            .select_sources(
                session,
                cursor,
                SourceType::Monitor.into(),
                false,
                None,
                PersistMode::DoNot,
            )
            .await
            .context("Falha ao configurar a seleção de tela.")?
            .response()
            .context("O portal recusou a seleção de tela.")?;
        let request = screencast
            .start(session, None)
            .await
            .context("Falha ao abrir o seletor de tela.")?;
        let selected = request.response().map_err(|error| match error {
            ashpd::Error::Response(ResponseError::Cancelled) => anyhow::anyhow!("Seleção de tela cancelada."),
            _ => anyhow::anyhow!("O portal Wayland não conseguiu iniciar a captura. Confira o backend ScreenCast e o PipeWire."),
        })?;
        let stream = selected
            .streams()
            .first()
            .context("Nenhuma tela foi selecionada.")?;
        let size = stream
            .size()
            .and_then(|(w, h)| (w > 1 && h > 1).then_some((w as u32, h as u32)));
        let node_id = stream.pipe_wire_node_id();
        let fd = screencast
            .open_pipe_wire_remote(session)
            .await
            .context("O portal não conseguiu abrir o PipeWire para a tela selecionada.")?;
        Ok((
            Self {
                _session: guard,
                fd,
                node_id,
            },
            size,
        ))
    }
}
