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
        let signal: Self = serde_json::from_slice(&json).context("Código inválido.")?;
        ensure!(
            signal.kind == kind,
            "Cole o código de resposta de quem vai assistir."
        );
        ensure!(
            signal.sdp.starts_with("v=0")
                && signal.sdp.lines().any(|l| l.starts_with("a=candidate:")),
            "O código não contém dados de conexão válidos."
        );
        Ok(signal)
    }
}
