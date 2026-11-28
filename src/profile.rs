use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

pub const BIO_LIMIT: usize = 160;
pub const AVATAR_BYTES: usize = 2048;
pub const ASSET_BYTES: usize = 88 * 1024;
pub const FULL_AVATAR_BYTES: usize = 44 * 1024;
pub const STATUS_LIMIT: usize = 64;
pub const PRONOUNS_LIMIT: usize = 32;

macro_rules! profile_choices {
    ($name:ident { $($variant:ident => $label:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant,)+
            #[default]
            #[serde(other)]
            Default,
        }

        impl $name {
            pub const ALL: &'static [Self] = &[Self::Default, $(Self::$variant,)+];
            pub fn label(self) -> &'static str {
                match self {
                    Self::Default => "Padrão",
                    $(Self::$variant => $label,)+
                }
            }
        }
    };
}

profile_choices!(NickFont {
    Monospace => "Monoespaçada",
    Pixel => "Pixel",
    Handwritten => "Pincel",
    Chunky => "Grossa",
    Glitch => "Glitch", Comic => "Quadrinhos", Bubbly => "Balão", Gothic => "Gótica", Arcade => "Arcade",
});
profile_choices!(NickEffect { Prismatic => "Prismático", Neon => "Neon", Gradient => "Gradiente", Gummy => "Gummy" });
profile_choices!(AvatarFrame { Copper => "Cobre", Crystal => "Cristal", Prism => "Prisma", Heart => "Coração", Square => "Quadrado", Holiday => "Natal", Flower => "Flores", Clouds => "Nuvens", Fire => "Fogo", Spin => "Órbita de luz" });
profile_choices!(Nameplate { Aurora => "Aurora", Ember => "Brasa", Orbit => "Órbita", Paws => "Toque de patas", Nebula => "Nebulosa", Digital => "Chuva digital", Ravens => "Corvos rubros", Brazil => "Brasil" });

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BadgeLevels {
    pub broadcast: u8,
    pub watch: u8,
}

impl BadgeLevels {
    pub const HOURS: [u64; 4] = [1, 10, 50, 100];

    pub fn from_seconds(broadcast: u64, watch: u64) -> Self {
        let level = |seconds| {
            Self::HOURS
                .iter()
                .take_while(|&&hours| seconds / 3600 >= hours)
                .count() as u8
        };
        Self {
            broadcast: level(broadcast),
            watch: level(watch),
        }
    }

    fn normalize(&mut self) {
        self.broadcast = self.broadcast.min(Self::HOURS.len() as u8);
        self.watch = self.watch.min(Self::HOURS.len() as u8);
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct HiddenBadges {
    pub broadcast: bool,
    pub watch: bool,
    pub owner: bool,
    pub creator: bool,
}

impl HiddenBadges {
    pub const ALL: Self = Self {
        broadcast: true,
        watch: true,
        owner: true,
        creator: true,
    };

    pub fn apply(self, levels: BadgeLevels) -> BadgeLevels {
        BadgeLevels {
            broadcast: if self.broadcast { 0 } else { levels.broadcast },
            watch: if self.watch { 0 } else { levels.watch },
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Profile {
    pub bio: String,
    pub status: String,
    pub pronouns: String,
    pub prism_colors: Option<[[u8; 3]; 3]>,
    pub card_colors: Option<[[u8; 3]; 2]>,
    pub hidden_badges: HiddenBadges,
    #[serde(rename = "typeface", alias = "font")]
    pub font: NickFont,
    pub color: Option<[u8; 3]>,
    pub effect: NickEffect,
    pub avatar_frame: AvatarFrame,
    pub nameplate: Nameplate,
    pub tag: ProfileTag,
    pub hide_badges: bool,
    pub member_since: Option<chrono::NaiveDate>,
}

impl Profile {
    pub fn normalize(&mut self) {
        self.tag.normalize();
        self.status = one_line(&self.status, STATUS_LIMIT);
        self.pronouns = one_line(&self.pronouns, PRONOUNS_LIMIT);
        if self.hide_badges {
            self.hidden_badges = HiddenBadges::ALL;
        }
        self.hide_badges = self.hidden_badges == HiddenBadges::ALL;
        self.member_since = self.member_since.filter(|date| {
            use chrono::Datelike;
            (2024..=9999).contains(&date.year())
        });
        self.bio = self
            .bio
            .trim()
            .chars()
            .filter(|&ch| !ch.is_control() || ch == '\n')
            .take(BIO_LIMIT)
            .collect();
    }
}

fn one_line(value: &str, limit: usize) -> String {
    value
        .trim()
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct ProfileTag {
    pub text: String,
    pub emote: String,
}

impl ProfileTag {
    pub const EMOTES: &'static [&'static str] =
        &["★", "♥", "⚡", "☾", "♫", "♛", "☀", "✿", "☁", "♦", "✦", "⚔"];

    fn normalize(&mut self) {
        let filtered: String = self
            .text
            .trim()
            .chars()
            .filter(|ch| {
                !ch.is_control() && !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            })
            .take(48)
            .collect();
        self.text = filtered
            .graphemes(true)
            .take(5)
            .collect::<String>()
            .trim()
            .to_owned();
        if !Self::EMOTES.contains(&self.emote.as_str()) {
            self.emote.clear();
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
    pub animated_avatar: bool,
    pub badges: BadgeLevels,
    pub creator_proof: Option<iroh::Signature>,
}

impl RoomProfile {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalize(&mut self) {
        self.style.normalize();
        self.badges.normalize();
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
            |bytes: &[u8], limit| (bytes.len() <= limit).then(|| STANDARD_NO_PAD.encode(bytes));
        Self {
            avatar: avatar.and_then(|bytes| encode(bytes, FULL_AVATAR_BYTES)),
            banner: banner.and_then(|bytes| encode(bytes, ASSET_BYTES)),
        }
    }

    pub fn normalize(&mut self) {
        for (slot, limit) in [
            (&mut self.avatar, FULL_AVATAR_BYTES),
            (&mut self.banner, ASSET_BYTES),
        ] {
            if slot
                .as_deref()
                .is_some_and(|image| decode_image(image, limit).is_none())
            {
                *slot = None;
            }
        }
    }

    pub fn empty(&self) -> bool {
        self.avatar.is_none() && self.banner.is_none()
    }
}

const CREATOR_KEY: &[u8; 32] = include_bytes!("../assets/janjinha-owner.pub");

pub fn creator_secret(code: &str) -> Option<iroh::SecretKey> {
    let code = code.trim().as_bytes();
    if code.len() != 64 {
        return None;
    }
    let mut seed = [0; 32];
    for (pair, byte) in code.chunks_exact(2).zip(&mut seed) {
        let hex = |value: u8| char::from(value).to_digit(16).map(|digit| digit as u8);
        *byte = hex(pair[0])? * 16 + hex(pair[1])?;
    }
    let key = iroh::SecretKey::from_bytes(&seed);
    (key.public().as_bytes() == CREATOR_KEY).then_some(key)
}

pub fn verify_creator(message: &[u8], proof: &iroh::Signature) -> bool {
    iroh::PublicKey::from_bytes(CREATOR_KEY).is_ok_and(|key| key.verify(message, proof).is_ok())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_keep_five_graphemes_and_only_known_emotes() {
        let mut profile = Profile {
            tag: ProfileTag {
                text: "a\u{0301}👩‍💻B12X".into(),
                emote: "★".into(),
            },
            ..Default::default()
        };
        profile.normalize();
        assert_eq!(profile.tag.text, "a\u{0301}👩‍💻B12");
        assert_eq!(profile.tag.emote, "★");
        profile.tag.emote = "unknown".into();
        profile.normalize();
        assert!(profile.tag.emote.is_empty());
    }

    #[test]
    fn badges_upgrade_at_completed_hour_thresholds() {
        assert_eq!(
            BadgeLevels::from_seconds(3599, 3600),
            BadgeLevels {
                broadcast: 0,
                watch: 1
            }
        );
        assert_eq!(
            BadgeLevels::from_seconds(36000, 360000),
            BadgeLevels {
                broadcast: 2,
                watch: 4
            }
        );
        assert_eq!(BadgeLevels::from_seconds(u64::MAX, 0).broadcast, 4);
    }

    #[test]
    fn visual_profiles_read_old_font_and_emit_a_backward_compatible_field() {
        let profile: RoomProfile =
            serde_json::from_str(r#"{"font":"monospace","bio":"Olá"}"#).unwrap();
        assert_eq!(profile.style.font, NickFont::Monospace);
        let data = serde_json::to_value(&profile).unwrap();
        assert_eq!(data.get("typeface").unwrap(), "monospace");
        assert!(data.get("font").is_none());
    }

    #[test]
    fn an_unrelated_key_cannot_claim_creator() {
        let key = iroh::SecretKey::generate();
        let message = b"creator-test";
        assert!(!verify_creator(message, &key.sign(message)));
        assert!(creator_secret("incorrect").is_none());
    }
}
