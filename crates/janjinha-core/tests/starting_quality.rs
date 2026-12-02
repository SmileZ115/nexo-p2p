//! The profile an automatic broadcast starts at, from the encoder benchmark
//! (frames per second of a full 1080p pipeline) and the measured upload. It
//! is also the highest profile the quality ladder may reach, so a 30 fps
//! start would keep the whole broadcast at 30 fps.

use janjinha_core::quality::Quality;

fn start(encoder_fps_at_1080p: u32, upload_kbps: u32) -> (u32, u32, u32) {
    let profile = Quality::Auto {
        upload_kbps: Some(upload_kbps),
    }
    .initial(encoder_fps_at_1080p, 1);
    (profile.width, profile.height, profile.fps)
}

#[test]
fn a_machine_that_encodes_1080p_at_50_fps_starts_at_720p60() {
    // 720p60 is fewer pixels per second than 1080p30.
    assert_eq!(start(50, 100_000), (1280, 720, 60));
}

#[test]
fn a_fast_machine_on_a_modest_upload_starts_at_1080p60() {
    // The ladder lowers resolution if the bitrate cannot keep 1080p60.
    assert_eq!(start(120, 10_000), (1920, 1080, 60));
}

#[test]
fn a_machine_that_encodes_1080p_at_20_fps_still_starts_at_60_fps() {
    // 540p60 needs about a quarter of 1080p60's pixels; the ladder steps
    // down to it if 720p60 is too much.
    assert_eq!(start(20, 100_000).2, 60);
}
