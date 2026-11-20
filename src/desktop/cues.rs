use std::f32::consts::TAU;

use anyhow::{Context, Result, bail};
use gst::prelude::*;
use tokio::{runtime::Handle, sync::mpsc};

use crate::diagnostics::Diagnostics;

#[derive(Clone, Copy)]
pub enum Cue {
    RoomJoined,
    RoomLeft,
    ViewerJoined,
    ViewerLeft,
}

pub struct Cues(mpsc::Sender<Cue>);

impl Cues {
    pub fn new(runtime: &Handle, log: Diagnostics) -> Self {
        let (sender, mut receiver) = mpsc::channel(6);
        runtime.spawn(async move {
            while let Some(cue) = receiver.recv().await {
                if let Ok(Err(error)) = tokio::task::spawn_blocking(move || play(cue)).await {
                    log.warn(
                        "notificação",
                        format_args!("Falha na reprodução do aviso sonoro · {error:#}"),
                    );
                }
            }
        });
        Self(sender)
    }

    pub fn play(&self, cue: Cue) {
        let _ = self.0.try_send(cue);
    }
}

fn play(cue: Cue) -> Result<()> {
    let (first, second) = match cue {
        Cue::RoomJoined => (554.0, 740.0),
        Cue::RoomLeft => (740.0, 554.0),
        Cue::ViewerJoined => (660.0, 880.0),
        Cue::ViewerLeft => (880.0, 660.0),
    };
    const SAMPLES: usize = 2880;
    let mut bytes = Vec::with_capacity(SAMPLES * 4);
    for pitch in [first, second] {
        for index in 0..SAMPLES {
            let t = index as f32 / SAMPLES as f32;
            let envelope = (t * std::f32::consts::PI).sin();
            let wave = (TAU * pitch * index as f32 / 48_000.0).sin();
            let value = (wave * envelope * 3700.0) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    let output = if cfg!(windows) {
        "wasapi2sink low-latency=true"
    } else {
        "pulsesink client-name=Janjinha buffer-time=40000 latency-time=10000"
    };
    let pipeline = gst::parse::launch(&format!(
        "appsrc name=cue format=time caps=audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=1 ! audioconvert ! audioresample ! {output}"
    ))?.downcast::<gst::Pipeline>().map_err(|_| anyhow::anyhow!("Aviso sonoro indisponível."))?;
    let result = (|| {
        let source = pipeline
            .by_name("cue")
            .and_downcast::<gst_app::AppSrc>()
            .context("Fonte do aviso indisponível.")?;
        pipeline.set_state(gst::State::Playing)?;
        source.push_buffer(gst::Buffer::from_mut_slice(bytes))?;
        source.end_of_stream()?;
        if let Some(message) = pipeline.bus().and_then(|bus| {
            bus.timed_pop_filtered(
                gst::ClockTime::from_seconds(1),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
        }) {
            if let gst::MessageView::Error(error) = message.view() {
                bail!("{}", error.error());
            }
        }
        Ok(())
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}
