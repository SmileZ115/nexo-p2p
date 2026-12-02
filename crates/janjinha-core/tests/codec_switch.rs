//! When a running broadcast changes codec as viewers join and leave: at
//! once for a viewer that cannot decode it, and back to a more efficient
//! codec only once the room has settled.

use std::time::{Duration, Instant};

use janjinha_core::codec::{CodecSwitch, VideoCodec, VideoFormat};

const EVERYTHING: &[VideoFormat] = &[
    VideoFormat::Av1,
    VideoFormat::H265,
    VideoFormat::H264,
    VideoFormat::Vp8,
];

fn gpu_broadcast(current: VideoCodec) -> CodecSwitch {
    CodecSwitch::new(
        vec![
            VideoCodec::Av1Gpu,
            VideoCodec::H265Gpu,
            VideoCodec::H264Gpu,
            VideoCodec::Vp8,
        ],
        current,
    )
}

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn a_viewer_that_cannot_decode_the_codec_gets_a_switch_at_once() {
    let t0 = Instant::now();
    let mut switch = gpu_broadcast(VideoCodec::Av1Gpu);
    assert_eq!(switch.decide(t0, [Some(EVERYTHING)]), None);

    // A viewer on an older version joins.
    assert_eq!(
        switch.decide(t0 + secs(1), [Some(EVERYTHING), None]),
        Some(VideoCodec::H264Gpu)
    );
}

#[test]
fn the_better_codec_comes_back_only_once_the_room_settles() {
    let t0 = Instant::now();
    let mut switch = gpu_broadcast(VideoCodec::H264Gpu);
    // The older viewer left at t0; it reconnects at 5 s and leaves again at 6 s.
    assert_eq!(switch.decide(t0, [Some(EVERYTHING)]), None);
    assert_eq!(switch.decide(t0 + secs(5), [Some(EVERYTHING), None]), None);
    assert_eq!(switch.decide(t0 + secs(6), [Some(EVERYTHING)]), None);
    assert_eq!(switch.decide(t0 + secs(15), [Some(EVERYTHING)]), None);
    assert_eq!(
        switch.decide(t0 + secs(16), [Some(EVERYTHING)]),
        Some(VideoCodec::Av1Gpu)
    );
}

#[test]
fn a_codec_that_failed_to_start_is_not_tried_again() {
    let t0 = Instant::now();
    let mut switch = gpu_broadcast(VideoCodec::H264Gpu);
    switch.failed(VideoCodec::Av1Gpu);
    assert_eq!(switch.decide(t0, []), None);
    assert_eq!(switch.decide(t0 + secs(10), []), Some(VideoCodec::H265Gpu));
}

#[test]
fn after_a_switch_the_new_codec_is_kept() {
    let t0 = Instant::now();
    let mut switch = gpu_broadcast(VideoCodec::Av1Gpu);
    let older_viewer_joins = switch.decide(t0, [Some(EVERYTHING), None]);
    assert_eq!(older_viewer_joins, Some(VideoCodec::H264Gpu));
    switch.switched(VideoCodec::H264Gpu);
    assert_eq!(switch.decide(t0 + secs(1), [Some(EVERYTHING), None]), None);
    assert_eq!(switch.current(), VideoCodec::H264Gpu);
}

/// A viewer on an older version builds one decoder, for the codec its invite
/// names, and never changes it: the invite names the codec such a viewer
/// would get, whatever the broadcast runs now.
#[test]
fn an_invite_names_the_codec_an_older_viewer_decodes() {
    let mut switch = gpu_broadcast(VideoCodec::Av1Gpu);
    assert_eq!(switch.offered(), Some(VideoCodec::H264Gpu));

    // Without an H.264 encoder, an older viewer would get VP8.
    switch.failed(VideoCodec::H264Gpu);
    assert_eq!(switch.offered(), Some(VideoCodec::Vp8));
}
