use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering::Relaxed},
};

use anyhow::{Context, Result};
use eframe::egui;
use gst::prelude::*;

use crate::viewer;

#[derive(Clone)]
pub struct Preview {
    gate: gst::Element,
    enabled: Arc<AtomicBool>,
    output: Arc<Mutex<Output>>,
}

#[derive(Default)]
struct Output {
    target: Option<(egui::Context, egui::ViewportId)>,
    frame: Option<gst::Sample>,
}

impl Preview {
    pub fn attach(pipeline: &gst::Pipeline, enabled: bool) -> Result<Self> {
        let gate = pipeline
            .by_name("preview_gate")
            .context("Controle de prévia indisponível.")?;
        let sink = pipeline
            .by_name("preview_frames")
            .and_downcast::<gst_app::AppSink>()
            .context("Saída de prévia indisponível.")?;
        let output = Arc::new(Mutex::new(Output::default()));
        let weak = Arc::downgrade(&output);
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    if let Some(output) = weak.upgrade() {
                        let target = {
                            let mut output = output.lock().unwrap();
                            if output.target.is_some() {
                                output.frame = Some(sample);
                            }
                            output.target.clone()
                        };
                        if let Some((ctx, viewport)) = target {
                            ctx.request_repaint_of(viewport);
                        }
                    }
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        Ok(Self {
            gate,
            enabled: Arc::new(AtomicBool::new(enabled)),
            output,
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Relaxed);
        if !enabled {
            self.set_target(None);
        }
    }

    pub fn set_target(&self, target: Option<(egui::Context, egui::ViewportId)>) {
        let visible = target.is_some();
        let changed = {
            let mut output = self.output.lock().unwrap();
            let changed = output.target.is_some() != visible;
            output.target = target;
            if !visible {
                output.frame = None;
            }
            changed
        };
        if changed {
            self.gate.set_property("drop", !visible);
        }
    }

    pub fn frame(&self) -> Result<Option<egui::ColorImage>> {
        let sample = self.output.lock().unwrap().frame.take();
        sample.as_ref().map(viewer::image).transpose()
    }
}
