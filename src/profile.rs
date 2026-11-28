use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use serde::{Deserialize, Serialize};

pub const BIO_LIMIT: usize = 160;
pub const AVATAR_BYTES: usize = 2048;
pub const ASSET_BYTES: usize = 48 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NickFont {
    #[default]
    Proportional,
    Monospace,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Profile {
    pub bio: String,
    pub font: NickFont,
    pub color: Option<[u8; 3]>,
}

impl Profile {
    pub fn normalize(&mut self) {
        self.bio = self
            .bio
            .trim()
            .chars()
            .filter(|&ch| !ch.is_control() || ch == '\n')
            .take(BIO_LIMIT)
            .collect();
    }

    pub fn nick_text(&self, nick: &str) -> eframe::egui::RichText {
        use eframe::egui::{Color32, FontFamily, RichText};
        let text = RichText::new(nick).family(match self.font {
            NickFont::Proportional => FontFamily::Proportional,
            NickFont::Monospace => FontFamily::Monospace,
        });
        match self.color {
            Some([r, g, b]) => text.color(Color32::from_rgb(r, g, b)),
            None => text,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RoomProfile {
    #[serde(flatten)]
    pub style: Profile,
    pub avatar: Option<String>,
    pub images: Option<uuid::Uuid>,
}

impl RoomProfile {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalize(&mut self) {
        self.style.normalize();
        if self.avatar_bytes().is_none() {
            self.avatar = None;
        }
    }

    pub fn avatar_bytes(&self) -> Option<Vec<u8>> {
        decode_image(self.avatar.as_ref()?, AVATAR_BYTES)
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ProfileImages {
    pub avatar: Option<String>,
    pub banner: Option<String>,
}

impl ProfileImages {
    pub fn new(avatar: Option<&[u8]>, banner: Option<&[u8]>) -> Self {
        let encode =
            |bytes: &[u8]| (bytes.len() <= ASSET_BYTES).then(|| STANDARD_NO_PAD.encode(bytes));
        Self {
            avatar: avatar.and_then(encode),
            banner: banner.and_then(encode),
        }
    }

    pub fn normalize(&mut self) {
        for slot in [&mut self.avatar, &mut self.banner] {
            if slot
                .as_deref()
                .is_some_and(|image| decode_image(image, ASSET_BYTES).is_none())
            {
                *slot = None;
            }
        }
    }

    pub fn empty(&self) -> bool {
        self.avatar.is_none() && self.banner.is_none()
    }
}

pub fn decode_image(data: &str, limit: usize) -> Option<Vec<u8>> {
    if data.len() > (limit * 4).div_ceil(3) {
        return None;
    }
    STANDARD_NO_PAD
        .decode(data)
        .ok()
        .filter(|bytes| bytes.len() <= limit)
}
