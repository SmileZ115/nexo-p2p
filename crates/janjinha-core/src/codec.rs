//! Which video encoder a broadcast runs, decided without touching GStreamer.

use serde::{Deserialize, Serialize};

/// The encoder the user picked in the settings.
#[derive(Clone, Copy, Default, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoEncoder {
    #[default]
    Automatic,
    Vp8,
    OpenH264,
}

impl VideoEncoder {
    pub const ALL: [Self; 3] = [Self::Automatic, Self::Vp8, Self::OpenH264];

    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automático",
            Self::Vp8 => "VP8 · CPU",
            Self::OpenH264 => "OpenH264 · CPU",
        }
    }
}

/// Video format on the wire: what a viewer has to decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum VideoFormat {
    Vp8,
    H264,
    H265,
    Av1,
}

impl VideoFormat {
    /// Every format, most efficient first.
    pub const ALL: [Self; 4] = [Self::Av1, Self::H265, Self::H264, Self::Vp8];

    /// Name used in offers, subscriptions and logs.
    pub fn name(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::H264 => "H264",
            Self::H265 => "H265",
            Self::Av1 => "AV1",
        }
    }

    /// Bitrate this format needs for the picture H.264 gives at the same
    /// resolution and frame rate. Conservative figures for the hardware
    /// encoders a broadcast uses, which gain less than software ones.
    pub fn bitrate_factor(self) -> f64 {
        match self {
            Self::Vp8 | Self::H264 => 1.0,
            Self::H265 => 0.75,
            Self::Av1 => 0.6,
        }
    }

    /// The format called `name`; `None` for one this version does not know.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|format| format.name() == name)
    }
}

/// What a viewer that does not say what it decodes (0.22.12 and older) can
/// decode.
pub const OLDER_VIEWER_DECODES: &[VideoFormat] = &[VideoFormat::H264, VideoFormat::Vp8];

/// The encoder family a broadcast actually runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Vp8,
    H264Gpu,
    OpenH264,
    H265Gpu,
    Av1Gpu,
}

impl VideoCodec {
    /// Shown to the user and stored with the benchmark result
    /// (`Performance::encoder`), which is matched against it later.
    pub fn label(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8 · CPU",
            Self::H264Gpu => "H.264 · GPU",
            Self::OpenH264 => "OpenH264 · CPU",
            Self::H265Gpu => "H.265 · GPU",
            Self::Av1Gpu => "AV1 · GPU",
        }
    }

    /// The format this encoder produces.
    pub fn format(self) -> VideoFormat {
        match self {
            Self::Vp8 => VideoFormat::Vp8,
            Self::H264Gpu | Self::OpenH264 => VideoFormat::H264,
            Self::H265Gpu => VideoFormat::H265,
            Self::Av1Gpu => VideoFormat::Av1,
        }
    }

    /// Codec announced to viewers in the MoQ offer.
    pub fn codec_name(self) -> &'static str {
        self.format().name()
    }

    /// Whether it runs on a hardware encoder fed from GPU memory.
    pub fn is_gpu(self) -> bool {
        matches!(self, Self::H264Gpu | Self::H265Gpu | Self::Av1Gpu)
    }
}

/// Encoders this machine offers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Encoders {
    /// A hardware H.264 encoder may be used (allowed in the settings and present).
    pub gpu: bool,
    /// A hardware H.265 encoder may be used.
    pub gpu_h265: bool,
    /// A hardware AV1 encoder may be used.
    pub gpu_av1: bool,
    /// The OpenH264 software encoder is installed.
    pub openh264: bool,
}

/// Codecs to try for `preference`, best first. The broadcast and the startup
/// benchmark both take the first one that works, so the benchmark always
/// measures the codec that will be streamed. With a GPU, the broadcast may
/// later switch to a later candidate that every viewer decodes
/// (`negotiate`).
pub fn candidates(preference: VideoEncoder, available: Encoders) -> Vec<VideoCodec> {
    match preference {
        VideoEncoder::Vp8 => vec![VideoCodec::Vp8],
        VideoEncoder::OpenH264 => vec![VideoCodec::OpenH264],
        VideoEncoder::Automatic => {
            let gpu: Vec<_> = [
                (available.gpu_av1, VideoCodec::Av1Gpu),
                (available.gpu_h265, VideoCodec::H265Gpu),
                (available.gpu, VideoCodec::H264Gpu),
            ]
            .into_iter()
            .filter_map(|(present, codec)| present.then_some(codec))
            .collect();
            if !gpu.is_empty() {
                gpu.into_iter().chain([VideoCodec::Vp8]).collect()
            } else if available.openh264 {
                vec![VideoCodec::OpenH264]
            } else {
                vec![VideoCodec::Vp8]
            }
        }
    }
}

/// The codec a broadcast should run: the first of `candidates` that every
/// viewer decodes. Each viewer is the list of formats it said it decodes, or
/// `None` for a viewer that did not say (`OLDER_VIEWER_DECODES`). When no
/// candidate suits everyone, the last (most compatible) one; `None` only
/// without candidates.
pub fn negotiate<'a>(
    candidates: &[VideoCodec],
    viewers: impl IntoIterator<Item = Option<&'a [VideoFormat]>>,
) -> Option<VideoCodec> {
    let viewers: Vec<&[VideoFormat]> = viewers
        .into_iter()
        .map(|decodes| decodes.unwrap_or(OLDER_VIEWER_DECODES))
        .collect();
    candidates
        .iter()
        .copied()
        .find(|codec| viewers.iter().all(|decodes| decodes.contains(&codec.format())))
        .or_else(|| candidates.last().copied())
}
