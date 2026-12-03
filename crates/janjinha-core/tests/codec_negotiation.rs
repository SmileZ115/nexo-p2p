//! Which codec a broadcast runs, given what its GPU encodes and what each
//! viewer decodes: H.265 and AV1 carry the same picture in less bitrate, but
//! only if every viewer can decode them.

use janjinha_core::codec::{Encoders, VideoCodec, VideoEncoder, VideoFormat, candidates, negotiate};

const EVERYTHING: &[VideoFormat] = &[
    VideoFormat::Av1,
    VideoFormat::H265,
    VideoFormat::H264,
    VideoFormat::Vp8,
];
const UP_TO_HEVC: &[VideoFormat] = &[VideoFormat::H265, VideoFormat::H264, VideoFormat::Vp8];
const H264_ONLY: &[VideoFormat] = &[VideoFormat::H264, VideoFormat::Vp8];

const GPU_CODECS: &[VideoCodec] = &[
    VideoCodec::Av1Gpu,
    VideoCodec::H265Gpu,
    VideoCodec::H264Gpu,
    VideoCodec::Vp8,
];

#[test]
fn with_no_viewers_yet_the_best_codec_the_gpu_encodes_is_used() {
    assert_eq!(negotiate(GPU_CODECS, []), Some(VideoCodec::Av1Gpu));
}

#[test]
fn every_viewer_must_decode_the_codec() {
    assert_eq!(
        negotiate(GPU_CODECS, [Some(EVERYTHING), Some(UP_TO_HEVC)]),
        Some(VideoCodec::H265Gpu)
    );
    assert_eq!(
        negotiate(GPU_CODECS, [Some(EVERYTHING), Some(H264_ONLY), Some(UP_TO_HEVC)]),
        Some(VideoCodec::H264Gpu)
    );
}

#[test]
fn a_viewer_on_an_older_version_gets_h264() {
    // 0.22.12 and older viewers do not say what they decode.
    assert_eq!(
        negotiate(GPU_CODECS, [Some(EVERYTHING), None]),
        Some(VideoCodec::H264Gpu)
    );
}

#[test]
fn when_no_codec_suits_every_viewer_the_most_compatible_one_is_used() {
    let hevc_or_h264 = [VideoCodec::H265Gpu, VideoCodec::H264Gpu];
    assert_eq!(
        negotiate(&hevc_or_h264, [Some(&[VideoFormat::Vp8][..])]),
        Some(VideoCodec::H264Gpu)
    );
}

#[test]
fn formats_round_trip_through_their_names_and_unknown_names_are_ignored() {
    for format in EVERYTHING {
        assert_eq!(VideoFormat::from_name(format.name()), Some(*format));
    }
    assert_eq!(VideoFormat::from_name("VVC"), None);
}

#[test]
fn automatic_with_a_gpu_tries_av1_then_hevc_then_h264_then_vp8() {
    let gpu = Encoders {
        gpu: true,
        gpu_h265: true,
        gpu_av1: true,
        openh264: true,
    };
    assert_eq!(candidates(VideoEncoder::Automatic, gpu), GPU_CODECS);

    let no_av1 = Encoders {
        gpu_av1: false,
        ..gpu
    };
    assert_eq!(
        candidates(VideoEncoder::Automatic, no_av1),
        [VideoCodec::H265Gpu, VideoCodec::H264Gpu, VideoCodec::Vp8]
    );
}
