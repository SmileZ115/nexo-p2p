use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

#[path = "profile/recognition.rs"]
pub mod recognition;

pub const BIO_LIMIT: usize = 160;
pub const AVATAR_BYTES: usize = 2048;
pub const ASSET_BYTES: usize = 88 * 1024;
pub const FULL_AVATAR_BYTES: usize = 100 * 1024;
// Keep the encoded pair within the existing 192 KiB room frame.
pub const PROFILE_IMAGE_BYTES: usize = 132 * 1024;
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

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Faction {
    Aurora,
    Forge,
    Tide,
    Grove,
}

impl Faction {
    pub const ALL: [Self; 4] = [Self::Aurora, Self::Forge, Self::Tide, Self::Grove];

    pub fn label(self) -> &'static str {
        match self {
            Self::Aurora => "Aurora",
            Self::Forge => "Forja",
            Self::Tide => "Maré",
            Self::Grove => "Bosque",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Aurora => "Criatividade e novas ideias",
            Self::Forge => "Foco e coragem",
            Self::Tide => "Curiosidade e adaptação",
            Self::Grove => "Acolhimento e cooperação",
        }
    }

    pub fn from_answers(answers: &[Self]) -> Option<Self> {
        Self::ALL
            .into_iter()
            .filter_map(|faction| {
                let first = answers.iter().position(|&answer| answer == faction)?;
                let count = answers.iter().filter(|&&answer| answer == faction).count();
                Some((faction, count, std::cmp::Reverse(first)))
            })
            .max_by_key(|&(_, count, first)| (count, first))
            .map(|(faction, _, _)| faction)
    }
}

pub const AGE_LABELS: [&str; 5] = ["Perfil recente", "1 mês", "6 meses", "1 ano", "2 anos"];

pub fn account_age(created: chrono::NaiveDate, today: chrono::NaiveDate) -> u8 {
    [0, 1, 6, 12, 24]
        .iter()
        .take_while(|&&months| {
            created
                .checked_add_months(chrono::Months::new(months))
                .is_some_and(|date| date <= today)
        })
        .count() as u8
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct BadgeLevels {
    pub broadcast: u8,
    pub watch: u8,
    #[serde(skip_serializing_if = "is_zero")]
    pub broadcast_seconds: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub watch_seconds: u64,
    pub multistream: bool,
    pub regular: bool,
    pub night_owl: bool,
    pub lan: bool,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub challenges_completed: u32,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

impl BadgeLevels {
    pub const CHALLENGE_THRESHOLDS: [u32; 8] = [1, 3, 6, 10, 15, 25, 40, 60];

    pub fn challenge_level(completed: u32) -> u8 {
        Self::CHALLENGE_THRESHOLDS.partition_point(|&limit| limit <= completed) as u8
    }

    pub const THRESHOLDS: [u64; 14] = [
        1800,
        3600,
        5 * 3600,
        10 * 3600,
        15 * 3600,
        20 * 3600,
        25 * 3600,
        35 * 3600,
        50 * 3600,
        75 * 3600,
        115 * 3600,
        175 * 3600,
        265 * 3600,
        400 * 3600,
    ];

    pub fn from_seconds(broadcast_seconds: u64, watch_seconds: u64) -> Self {
        let level = |seconds| Self::THRESHOLDS.partition_point(|&limit| limit <= seconds) as u8;
        Self {
            broadcast: level(broadcast_seconds),
            watch: level(watch_seconds),
            broadcast_seconds,
            watch_seconds,
            ..Self::default()
        }
    }

    fn normalize(&mut self) {
        if self.broadcast_seconds == 0 {
            self.broadcast = self.broadcast.min(4);
        } else {
            self.broadcast = Self::from_seconds(self.broadcast_seconds, 0).broadcast;
        }
        if self.watch_seconds == 0 {
            self.watch = self.watch.min(4);
        } else {
            self.watch = Self::from_seconds(0, self.watch_seconds).watch;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct HiddenBadges {
    pub broadcast: bool,
    pub watch: bool,
    pub owner: bool,
    pub creator: bool,
    pub ambassador: bool,
    pub pioneer: bool,
    pub age: bool,
    pub faction: bool,
    pub multistream: bool,
    pub regular: bool,
    pub night_owl: bool,
    pub lan: bool,
    pub challenges: bool,
}

impl HiddenBadges {
    pub const ALL: Self = Self {
        broadcast: true,
        watch: true,
        owner: true,
        creator: true,
        ambassador: true,
        pioneer: true,
        age: true,
        faction: true,
        multistream: true,
        regular: true,
        night_owl: true,
        lan: true,
        challenges: true,
    };

    pub fn apply(self, levels: BadgeLevels) -> BadgeLevels {
        BadgeLevels {
            broadcast: if self.broadcast { 0 } else { levels.broadcast },
            watch: if self.watch { 0 } else { levels.watch },
            broadcast_seconds: if self.broadcast {
                0
            } else {
                levels.broadcast_seconds
            },
            watch_seconds: if self.watch { 0 } else { levels.watch_seconds },
            multistream: !self.multistream && levels.multistream,
            regular: !self.regular && levels.regular,
            night_owl: !self.night_owl && levels.night_owl,
            lan: !self.lan && levels.lan,
            challenges_completed: if self.challenges {
                0
            } else {
                levels.challenges_completed
            },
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub faction: Option<Faction>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recognition: Option<recognition::Recognition>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age: Option<u8>,
}

impl RoomProfile {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    pub fn normalize(&mut self) {
        self.style.normalize();
        self.badges.normalize();
        self.age = self
            .age
            .filter(|age| (1..=AGE_LABELS.len() as u8).contains(age));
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
        let avatar = avatar.filter(|bytes| bytes.len() <= FULL_AVATAR_BYTES);
        let banner_limit = ASSET_BYTES.min(PROFILE_IMAGE_BYTES - avatar.map_or(0, <[u8]>::len));
        Self {
            avatar: avatar.and_then(|bytes| encode(bytes, FULL_AVATAR_BYTES)),
            banner: banner.and_then(|bytes| encode(bytes, banner_limit)),
        }
    }

    pub fn normalize(&mut self) {
        if self
            .avatar
            .as_deref()
            .is_some_and(|image| decode_image(image, FULL_AVATAR_BYTES).is_none())
        {
            self.avatar = None;
        }
        let used = self
            .avatar
            .as_deref()
            .map_or(0, |encoded| encoded.len() * 3 / 4);
        let banner_limit = ASSET_BYTES.min(PROFILE_IMAGE_BYTES - used);
        if self
            .banner
            .as_deref()
            .is_some_and(|image| decode_image(image, banner_limit).is_none())
        {
            self.banner = None;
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
    fn age_uses_calendar_milestones_and_factions_use_the_first_answer_to_break_ties() {
        let date = |year, month, day| chrono::NaiveDate::from_ymd_opt(year, month, day).unwrap();
        let created = date(2026, 1, 31);
        assert_eq!(account_age(created, date(2026, 1, 29)), 0);
        assert_eq!(account_age(created, date(2026, 2, 28)), 2);
        assert_eq!(account_age(created, date(2028, 1, 31)), 5);
        use Faction::*;
        assert_eq!(
            Faction::from_answers(&[Tide, Grove, Forge, Grove, Tide]),
            Some(Tide)
        );
        assert_eq!(
            Faction::from_answers(&[Tide, Grove, Forge, Grove, Grove]),
            Some(Grove)
        );
    }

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
    fn badges_upgrade_at_each_threshold() {
        for (index, &threshold) in BadgeLevels::THRESHOLDS.iter().enumerate() {
            let badges = BadgeLevels::from_seconds(threshold - 1, threshold);
            assert_eq!(usize::from(badges.broadcast), index);
            assert_eq!(usize::from(badges.watch), index + 1);
            assert_eq!(badges.watch_seconds, threshold);
        }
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
