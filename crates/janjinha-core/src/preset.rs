use serde::Serialize;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Preset {
    pub id: &'static str,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        id: "720p30",
        width: 1280,
        height: 720,
        fps: 30,
        kbps: 3000,
    },
    Preset {
        id: "1080p30",
        width: 1920,
        height: 1080,
        fps: 30,
        kbps: 5000,
    },
    Preset {
        id: "1080p60",
        width: 1920,
        height: 1080,
        fps: 60,
        kbps: 8000,
    },
];
