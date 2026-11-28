use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const PREFIX: &str = "nx1.";
const MAX_ENCODED: usize = 96_000;
const MAX_DECODED: usize = 64_000;

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Offer,
    Answer,
}

#[derive(Deserialize, Serialize)]
pub struct Signal {
    pub kind: Kind,
    pub id: Uuid,
    pub sdp: String,
    #[serde(default)]
    pub lan: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nick: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

pub const NICK_LIMIT: usize = 24;

pub fn nickname(value: &str) -> Option<String> {
    use unicode_segmentation::UnicodeSegmentation;
    let clean = clean(value, 96)?;
    Some(
        clean
            .graphemes(true)
            .take(NICK_LIMIT)
            .collect::<String>()
            .trim()
            .to_owned(),
    )
}

pub fn stream_title(value: &str) -> Option<String> {
    clean(value, 48)
}

fn clean(value: &str, limit: usize) -> Option<String> {
    let clean: String = value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect();
    (!clean.is_empty()).then_some(clean)
}

impl Signal {
    pub fn encode(&self) -> Result<String> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&serde_json::to_vec(self)?)?;
        Ok(format!(
            "{PREFIX}{}",
            URL_SAFE_NO_PAD.encode(encoder.finish()?)
        ))
    }

    pub fn decode(code: &str, kind: Kind) -> Result<Self> {
        ensure!(code.len() <= MAX_ENCODED, "Este código é grande demais.");
        let code: String = code.chars().filter(|c| !c.is_ascii_whitespace()).collect();
        let payload = code
            .strip_prefix(PREFIX)
            .context("O código deve começar com nx1.")?;
        let compressed = URL_SAFE_NO_PAD
            .decode(payload)
            .context("O código parece incompleto. Copie-o inteiro.")?;
        let mut json = Vec::new();
        ZlibDecoder::new(compressed.as_slice())
            .take((MAX_DECODED + 1) as u64)
            .read_to_end(&mut json)
            .context("O código está corrompido.")?;
        ensure!(json.len() <= MAX_DECODED, "Este código é grande demais.");
        let mut signal: Self = serde_json::from_slice(&json).context("Código inválido.")?;
        signal.nick = signal.nick.as_deref().and_then(nickname);
        signal.title = signal.title.as_deref().and_then(stream_title);
        ensure!(
            signal.kind == kind,
            "{}",
            match kind {
                Kind::Offer => "Cole o convite de quem vai transmitir.",
                Kind::Answer => "Cole o código de resposta de quem vai assistir.",
            }
        );
        ensure!(
            signal.sdp.starts_with("v=0")
                && signal.sdp.lines().any(|l| l.starts_with("a=candidate:")),
            "O código não contém dados de conexão válidos."
        );
        Ok(signal)
    }
}
