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

/// The encoder family a broadcast actually runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Vp8,
    H264Gpu,
    OpenH264,
}

impl VideoCodec {
    /// Shown to the user and stored with the benchmark result
    /// (`Performance::encoder`), which is matched against it later.
    pub fn label(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8 · CPU",
            Self::H264Gpu => "H.264 · GPU",
            Self::OpenH264 => "OpenH264 · CPU",
        }
    }

    /// Codec announced to viewers in the MoQ offer.
    pub fn codec_name(self) -> &'static str {
        match self {
            Self::Vp8 => "VP8",
            Self::H264Gpu | Self::OpenH264 => "H264",
        }
    }
}

/// Encoders this machine offers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Encoders {
    /// A hardware H.264 encoder may be used (allowed in the settings and present).
    pub gpu: bool,
    /// The OpenH264 software encoder is installed.
    pub openh264: bool,
}

/// Codecs to try for `preference`, best first. The broadcast and the startup
/// benchmark both take the first one that works, so the benchmark always
/// measures the codec that will be streamed.
pub fn candidates(preference: VideoEncoder, available: Encoders) -> Vec<VideoCodec> {
    match preference {
        VideoEncoder::Vp8 => vec![VideoCodec::Vp8],
        VideoEncoder::OpenH264 => vec![VideoCodec::OpenH264],
        VideoEncoder::Automatic if available.gpu => vec![VideoCodec::H264Gpu, VideoCodec::Vp8],
        VideoEncoder::Automatic if available.openh264 => vec![VideoCodec::OpenH264],
        VideoEncoder::Automatic => vec![VideoCodec::Vp8],
    }
}
