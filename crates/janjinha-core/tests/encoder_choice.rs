//! Which encoders a broadcast (and its startup benchmark) tries, in order.

use janjinha_core::codec::{Encoders, VideoCodec, VideoEncoder, candidates};

#[test]
fn automatic_without_a_gpu_uses_openh264_when_installed_and_vp8_otherwise() {
    let with_openh264 = Encoders {
        gpu: false,
        openh264: true,
        ..Encoders::default()
    };
    assert_eq!(
        candidates(VideoEncoder::Automatic, with_openh264),
        [VideoCodec::OpenH264]
    );
    assert_eq!(
        candidates(VideoEncoder::Automatic, Encoders::default()),
        [VideoCodec::Vp8]
    );
}

#[test]
fn automatic_with_a_gpu_tries_hardware_h264_then_vp8() {
    let gpu = Encoders {
        gpu: true,
        openh264: true,
        ..Encoders::default()
    };
    assert_eq!(
        candidates(VideoEncoder::Automatic, gpu),
        [VideoCodec::H264Gpu, VideoCodec::Vp8]
    );
}

#[test]
fn an_explicit_encoder_is_the_only_candidate() {
    let everything = Encoders {
        gpu: true,
        openh264: true,
        ..Encoders::default()
    };
    assert_eq!(candidates(VideoEncoder::Vp8, everything), [VideoCodec::Vp8]);
    assert_eq!(
        candidates(VideoEncoder::OpenH264, Encoders::default()),
        [VideoCodec::OpenH264]
    );
}
