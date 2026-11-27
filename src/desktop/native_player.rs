use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use eframe::egui;
use gst::prelude::*;

use crate::shared_video::Snapshot;

pub(super) struct NativePlayer {
    bin: gst::Element,
    frames: gst_app::AppSink,
    playing: bool,
    rate: f64,
    texture: Option<egui::TextureHandle>,
    pub ended: bool,
}

impl NativePlayer {
    pub fn open(uri: &str) -> Result<Self> {
        let audio = gst::ElementFactory::make(if cfg!(windows) {
            "wasapi2sink"
        } else {
            "pulsesink"
        })
        .build()
        .context("Saída de áudio indisponível.")?;
        Self::open_with_audio(uri, &audio)
    }

    fn open_with_audio(uri: &str, audio: &gst::Element) -> Result<Self> {
        let output = gst::parse::bin_from_description(
            "videoconvertscale ! video/x-raw,format=RGBA,width=(int)[1,1600] ! appsink name=media_preview max-buffers=1 drop=true",
            true,
        )?;
        let frames = output
            .by_name("media_preview")
            .and_downcast::<gst_app::AppSink>()
            .context("Saída de vídeo indisponível.")?;
        let bin = gst::ElementFactory::make("playbin")
            .property("uri", uri)
            .property("video-sink", &output)
            .property("audio-sink", audio)
            .build()
            .context("Plugin de reprodução local indisponível.")?;
        let player = Self {
            bin,
            frames,
            playing: false,
            rate: 1.0,
            texture: None,
            ended: false,
        };
        player.bin.set_state(gst::State::Paused)?;
        Ok(player)
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let url = url::Url::from_file_path(path)
            .ok()
            .context("O endereço do arquivo é inválido.")?;
        Self::open(url.as_str())
    }

    pub fn playing(&self) -> bool {
        self.playing
    }

    pub fn play(&mut self, value: bool) -> Result<()> {
        if self.playing != value {
            self.bin.set_state(if value {
                gst::State::Playing
            } else {
                gst::State::Paused
            })?;
            self.playing = value;
        }
        Ok(())
    }

    pub fn volume(&self, value: f64, muted: bool) {
        if self.bin.property::<f64>("volume") != value {
            self.bin.set_property("volume", value);
        }
        if self.bin.property::<bool>("mute") != muted {
            self.bin.set_property("mute", muted);
        }
    }

    pub fn position(&self) -> Option<f64> {
        self.bin
            .query_position::<gst::ClockTime>()
            .map(|time| time.nseconds() as f64 / 1_000_000_000.0)
    }

    pub fn sync(&mut self, state: &Snapshot) -> Result<()> {
        let duration = self.bin.query_duration::<gst::ClockTime>();
        let target = duration.map_or(state.position, |duration| {
            state
                .position
                .min(duration.nseconds() as f64 / 1_000_000_000.0)
        });
        if let Some(position) = self.position()
            && ((position - target).abs() > if state.playing { 1.1 } else { 0.25 }
                || self.rate != state.rate)
            && self
                .bin
                .seek(
                    state.rate,
                    gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                    gst::SeekType::Set,
                    gst::ClockTime::from_nseconds((target * 1_000_000_000.0) as u64),
                    gst::SeekType::None,
                    gst::ClockTime::NONE,
                )
                .is_ok()
        {
            self.rate = state.rate;
            self.ended = false;
        }
        self.play(state.playing && !self.ended)
    }

    pub fn poll(&mut self, ctx: &egui::Context) -> Result<()> {
        if let Some(bus) = self.bin.bus() {
            for message in bus.iter() {
                match message.view() {
                    gst::MessageView::Error(error) => {
                        bail!(
                            "Não foi possível reproduzir a mídia neste dispositivo · {}",
                            error.error()
                        );
                    }
                    gst::MessageView::Eos(..) => self.ended = true,
                    _ => {}
                }
            }
        }
        let frame = self
            .frames
            .try_pull_sample(gst::ClockTime::ZERO)
            .or_else(|| self.frames.try_pull_preroll(gst::ClockTime::ZERO));
        if let Some(sample) = frame {
            let image = crate::viewer::image(&sample)?;
            if let Some(texture) = &mut self.texture {
                texture.set(image, egui::TextureOptions::LINEAR);
            } else {
                self.texture =
                    Some(ctx.load_texture("room-media", image, egui::TextureOptions::LINEAR));
            }
        }
        Ok(())
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        if let Some(texture) = &self.texture {
            let mut size = texture.size_vec2();
            size *= (ui.available_width() / size.x).min(320.0 / size.y).min(1.0);
            ui.image((texture.id(), size));
        }
    }
}

impl Drop for NativePlayer {
    fn drop(&mut self) {
        let _ = self.bin.set_state(gst::State::Null);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn local_webm_produces_a_frame_in_the_native_player() -> Result<()> {
    gst::init()?;
    let path = std::env::temp_dir().join(format!("janjinha-{}.webm", uuid::Uuid::new_v4()));
    let fixture = gst::parse::launch(
        "videotestsrc num-buffers=12 ! video/x-raw,width=160,height=90,framerate=30/1 ! vp8enc ! webmmux ! filesink name=fixture",
    )?.downcast::<gst::Pipeline>().unwrap();
    fixture
        .by_name("fixture")
        .unwrap()
        .set_property("location", path.to_str().unwrap());
    fixture.set_state(gst::State::Playing)?;
    let end = fixture.bus().unwrap().timed_pop_filtered(
        gst::ClockTime::from_seconds(4),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    );
    fixture.set_state(gst::State::Null)?;
    let decoded = (|| {
        anyhow::ensure!(
            end.is_some_and(|message| message.type_() == gst::MessageType::Eos),
            "Vídeo de teste não foi gerado."
        );
        let uri = url::Url::from_file_path(&path).unwrap();
        let sink = gst::ElementFactory::make("fakesink").build()?;
        let player = NativePlayer::open_with_audio(uri.as_str(), &sink)?;
        let frame = player
            .frames
            .try_pull_preroll(gst::ClockTime::from_seconds(4))
            .context("O player nativo não decodificou o WebM de teste.")?;
        assert_eq!(crate::viewer::image(&frame)?.size, [160, 90]);
        Ok(())
    })();
    let _ = std::fs::remove_file(&path);
    decoded
}

#[cfg(target_os = "linux")]
pub(super) async fn choose_file() -> Result<Option<PathBuf>> {
    let request = ashpd::desktop::file_chooser::SelectedFiles::open_file()
        .title("Abrir arquivo de mídia")
        .modal(true)
        .multiple(false)
        .send()
        .await?;
    let files = match request.response() {
        Ok(files) => files,
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(files.uris().first().and_then(|url| url.to_file_path().ok()))
}

#[cfg(windows)]
pub(super) async fn choose_file() -> Result<Option<PathBuf>> {
    tokio::task::spawn_blocking(|| {
        use std::{ffi::OsString, mem::size_of, os::windows::ffi::OsStringExt};
        use windows_sys::Win32::UI::Controls::Dialogs::{
            CommDlgExtendedError, GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST, OPENFILENAMEW,
        };
        let mut path = vec![0_u16; 32_768];
        let filter: Vec<_> = "Mídia\0*.mp4;*.webm;*.mkv;*.mp3;*.wav;*.flac;*.ogg;*.m4a;*.opus\0Todos os arquivos\0*.*\0\0".encode_utf16().collect();
        let mut options = OPENFILENAMEW {
            lStructSize: size_of::<OPENFILENAMEW>() as u32,
            lpstrFilter: filter.as_ptr(),
            lpstrFile: path.as_mut_ptr(),
            nMaxFile: path.len() as u32,
            Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
            ..Default::default()
        };
        if unsafe { GetOpenFileNameW(&mut options) } == 0 {
            let code = unsafe { CommDlgExtendedError() };
            if code != 0 { bail!("O seletor de arquivos do Windows falhou ({code})."); }
            return Ok(None);
        }
        let len = path.iter().position(|&value| value == 0).unwrap_or(path.len());
        Ok(Some(PathBuf::from(OsString::from_wide(&path[..len]))))
    }).await?
}
