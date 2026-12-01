use std::{
    collections::hash_map::DefaultHasher,
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, ensure};
use gst::prelude::*;

use crate::media::Preset;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    Normal,
    Right,
    UpsideDown,
    Left,
}

impl Rotation {
    pub const ALL: [Self; 4] = [Self::Normal, Self::Right, Self::UpsideDown, Self::Left];

    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "0°",
            Self::Right => "90°",
            Self::UpsideDown => "180°",
            Self::Left => "270°",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Self::Normal => "identity",
            Self::Right => "90r",
            Self::UpsideDown => "180",
            Self::Left => "90l",
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Effects {
    pub rotation: Rotation,
    pub mirror: bool,
    pub monochrome: bool,
    pub brightness: f64,
}

pub fn start_monitor() -> Option<gst::DeviceMonitor> {
    let monitor = gst::DeviceMonitor::new();
    monitor.add_filter(Some("Video/Source"), None);
    monitor.start().ok()?;
    Some(monitor)
}

pub fn devices() -> Vec<(u64, gst::Device)> {
    let Some(monitor) = start_monitor() else {
        return Vec::new();
    };
    let cameras = monitored_devices(&monitor);
    monitor.stop();
    cameras
}

pub fn monitored_devices(monitor: &gst::DeviceMonitor) -> Vec<(u64, gst::Device)> {
    let devices = monitor.devices();
    let mut cameras = Vec::new();
    for device in devices {
        let Ok(source) = device.create_element(None) else {
            continue;
        };
        let supported = source.factory().is_some_and(|factory| {
            matches!(
                factory.name().as_str(),
                "v4l2src" | "mfvideosrc" | "ksvideosrc"
            )
        });
        if !supported {
            continue;
        }
        let mut identity = DefaultHasher::new();
        device.display_name().hash(&mut identity);
        if let Some(properties) = device.properties() {
            properties.to_string().hash(&mut identity);
        }
        let key = identity.finish();
        if cameras.iter().all(|(existing, _)| *existing != key) {
            cameras.push((key, device));
        }
    }
    cameras
}

#[derive(Default)]
struct Output {
    subscribers: Vec<gst::glib::WeakRef<gst_app::AppSrc>>,
    error: Option<String>,
}

pub struct Feed {
    pipeline: gst::Pipeline,
    output: Arc<Mutex<Output>>,
}

impl Feed {
    pub fn open(device: gst::Device, preset: Preset, effects: Effects) -> Result<Self> {
        let source = device
            .create_element(None)
            .context("Não foi possível abrir a webcam.")?;
        let supported = device
            .caps()
            .context("A webcam não informou os formatos disponíveis.")?;
        let caps = [
            format!("video/x-raw,width={},height={},framerate={}/1;image/jpeg,width={},height={},framerate={}/1",
                     preset.width, preset.height, preset.fps, preset.width, preset.height, preset.fps),
            format!("video/x-raw,width={},height={};image/jpeg,width={},height={}",
                     preset.width, preset.height, preset.width, preset.height),
            "video/x-raw;image/jpeg".to_owned(),
        ]
        .into_iter()
        .filter_map(|wanted| wanted.parse::<gst::Caps>().ok())
        .map(|wanted| wanted.intersect(&supported))
        .find(|caps| !caps.is_empty())
        .context("A webcam precisa oferecer vídeo RAW ou MJPEG.")?;
        Self::from_source(source, caps, effects)
    }

    fn from_source(source: gst::Element, caps: gst::Caps, effects: Effects) -> Result<Self> {
        // Keep the physical device open while one broadcast replaces another.
        let pipeline = gst::Pipeline::builder().name("webcam").build();
        let jpeg = caps
            .structure(0)
            .is_some_and(|format| format.name() == "image/jpeg");
        let mut mode = caps;
        mode.truncate();
        let filter = gst::ElementFactory::make("capsfilter")
            .property("caps", &mode)
            .build()?;
        let sink = gst_app::AppSink::builder()
            .sync(false)
            .max_buffers(1)
            .drop(true)
            .enable_last_sample(false)
            .build();
        let mut elements = vec![source, filter];
        if jpeg {
            elements.push(gst::ElementFactory::make("jpegdec").build()?);
        }
        for method in [
            (effects.rotation != Rotation::Normal).then(|| effects.rotation.method()),
            effects.mirror.then_some("horiz"),
        ]
        .into_iter()
        .flatten()
        {
            elements.push(
                gst::ElementFactory::make("videoflip")
                    .property_from_str("video-direction", method)
                    .build()
                    .context("Componente de rotação da webcam indisponível.")?,
            );
        }
        if effects.monochrome || effects.brightness != 0.0 {
            elements.push(
                gst::ElementFactory::make("videobalance")
                    .property("saturation", if effects.monochrome { 0.0_f64 } else { 1.0 })
                    .property("brightness", effects.brightness)
                    .build()
                    .context("Componente de filtros da webcam indisponível.")?,
            );
        }
        elements.push(sink.clone().upcast());
        pipeline.add_many(&elements)?;
        gst::Element::link_many(&elements)?;
        let output = Arc::new(Mutex::new(Output::default()));
        let frames = output.clone();
        sink.set_callbacks(
            gst_app::AppSinkCallbacks::builder()
                .new_sample(move |sink| {
                    let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                    let mut frame = sample.buffer_owned().ok_or(gst::FlowError::Error)?;
                    let buffer = frame.make_mut();
                    buffer.set_pts(gst::ClockTime::NONE);
                    buffer.set_dts(gst::ClockTime::NONE);
                    let caps = sample.caps_owned();
                    let mut builder = gst::Sample::builder().buffer(&frame);
                    if let Some(caps) = &caps {
                        builder = builder.caps(caps);
                    }
                    let sample = builder.build();
                    frames.lock().unwrap().subscribers.retain(|weak| {
                        let Some(source) = weak.upgrade() else {
                            return false;
                        };
                        let _ = source.push_sample(&sample);
                        true
                    });
                    Ok(gst::FlowSuccess::Ok)
                })
                .build(),
        );
        let errors = output.clone();
        pipeline
            .bus()
            .context("A webcam ficou sem canal de eventos.")?
            .set_sync_handler(move |_, message| {
                let message = match message.view() {
                    gst::MessageView::Error(error) => {
                        Some(format!("Falha na webcam · {}", error.error()))
                    }
                    gst::MessageView::Eos(..) => Some("A webcam foi desligada.".into()),
                    _ => None,
                };
                if let Some(message) = message {
                    let mut output = errors.lock().unwrap();
                    for source in output
                        .subscribers
                        .iter()
                        .filter_map(gst::glib::WeakRef::upgrade)
                    {
                        let _ = source.post_message(
                            gst::message::Error::builder(gst::ResourceError::Read, &message)
                                .src(&source)
                                .build(),
                        );
                    }
                    output.error = Some(message);
                }
                gst::BusSyncReply::Drop
            });
        let feed = Self { pipeline, output };
        feed.pipeline.set_state(gst::State::Playing).context(
            "Não foi possível iniciar a webcam. Confira a permissão e se ela está ocupada.",
        )?;
        Ok(feed)
    }

    pub fn subscribe(&self, source: &gst_app::AppSrc) -> Result<()> {
        let mut output = self.output.lock().unwrap();
        ensure!(
            output.error.is_none(),
            "{}",
            output.error.as_deref().unwrap_or_default()
        );
        output.subscribers.push(source.downgrade());
        Ok(())
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

#[cfg(test)]
#[test]
fn a_camera_can_feed_two_overlapping_captures() -> Result<()> {
    gst::init()?;
    if gst::ElementFactory::find("jpegenc").is_none() {
        eprintln!("skipping a_camera_can_feed_two_overlapping_captures: jpegenc not found");
        return Ok(());
    }
    let source = gst::parse::bin_from_description("videotestsrc is-live=true ! jpegenc", true)?;
    let caps = "image/jpeg,width=160,height=90,framerate=30/1".parse::<gst::Caps>()?;
    let camera = Feed::from_source(source.upcast(), caps, Effects::default())?;
    let consumer = || -> Result<(gst::Pipeline, gst_app::AppSink)> {
        let pipeline = gst::parse::launch(
            "appsrc name=input is-live=true do-timestamp=true format=time ! appsink name=output sync=false",
        )?.downcast::<gst::Pipeline>().unwrap();
        let input = pipeline
            .by_name("input")
            .and_downcast::<gst_app::AppSrc>()
            .unwrap();
        let sink = pipeline
            .by_name("output")
            .and_downcast::<gst_app::AppSink>()
            .unwrap();
        camera.subscribe(&input)?;
        pipeline.set_state(gst::State::Playing)?;
        Ok((pipeline, sink))
    };
    let (first, first_sink) = consumer()?;
    let (second, second_sink) = consumer()?;
    let frames =
        [first_sink, second_sink].map(|sink| sink.try_pull_sample(gst::ClockTime::from_seconds(3)));
    first.set_state(gst::State::Null)?;
    second.set_state(gst::State::Null)?;
    for frame in frames {
        let frame = frame.context("A webcam de teste não entregou um quadro.")?;
        assert_eq!(
            frame.caps().unwrap().structure(0).unwrap().name(),
            "video/x-raw"
        );
        assert!(frame.buffer().unwrap().pts().is_some());
    }
    Ok(())
}
