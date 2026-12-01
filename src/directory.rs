use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use iroh::{EndpointAddr, PublicKey, SecretKey};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use std::{fmt::Write, sync::RwLock};

use crate::{direct::Contact, nostr};

const INVITE_DOMAIN: &[u8] = b"janjinha/encrypted-room/v1";
const KEYWORD_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const KEYWORD_LENGTH: usize = 24;
const INVITE_TTL_SECONDS: i64 = 15 * 60;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    username: String,
    public_key: String,
    timestamp: i64,
    signature: String,
    endpoint_hint: Option<String>,
}

pub fn username(value: &str) -> Result<String> {
    let value = value
        .trim()
        .strip_prefix('@')
        .unwrap_or(value.trim())
        .to_ascii_lowercase();
    ensure!(
        (3..=24).contains(&value.len())
            && value.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || matches!(byte, b'_' | b'.')),
        "Use de 3 a 24 caracteres. Letras sem acento, números, pontos e sublinhados são aceitos."
    );
    Ok(value)
}

fn registration(username: &str, secret: &SecretKey, timestamp: i64) -> Registration {
    let public_key = hex(secret.public().as_bytes());
    let message = format!("register_user:{username}:{public_key}:{timestamp}");
    Registration {
        username: username.to_owned(),
        public_key,
        timestamp,
        signature: hex(&secret.sign(message.as_bytes()).to_bytes()),
        endpoint_hint: None,
    }
}

fn verify_registration(reg: &Registration, expected_username: &str) -> Result<PublicKey> {
    ensure!(
        reg.username == expected_username,
        "Nome de usuário divergente."
    );
    let public = public_key(&reg.public_key)?;
    let message = format!(
        "register_user:{}:{}:{}",
        reg.username, reg.public_key, reg.timestamp
    );
    let sig_bytes = decode_hex::<64>(&reg.signature)?;
    let sig = iroh::Signature::from_bytes(&sig_bytes);
    public
        .verify(message.as_bytes(), &sig)
        .map_err(|_| anyhow!("Assinatura da identidade inválida."))?;
    Ok(public)
}

pub fn register(input: &str, secret: &SecretKey) -> Result<String> {
    let username = username(input)?;
    let read = read_relays();
    let d_tag = format!("janjinha:user:{username}");
    if let Ok(Some((existing_key, _))) = fetch_account(&read, &username) {
        if existing_key != secret.public() {
            bail!("Este nome de usuário já pertence a outra identidade.");
        }
        return Ok(username);
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    let claim = registration(&username, secret, now_ms);
    let nostr_key = nostr::derived_signing_key(secret)?;
    let event = nostr::Event::signed(
        &nostr_key,
        nostr::KIND_APP_DATA,
        vec![vec!["d".into(), d_tag]],
        serde_json::to_string(&claim)?,
        now_ms / 1000,
    )?;
    nostr::block_on(nostr::publish(&write_relays(), &event))??;
    Ok(username)
}

pub fn lookup(input: &str) -> Result<Contact> {
    let username = username(input)?;
    let relays = read_relays();
    let (public, hint) = fetch_account(&relays, &username)?
        .context("Conta não encontrada na rede Nostr.")?;
    if let Some(hint) = hint
        && let Ok(contact) = Contact::parse(&hint)
        && contact.address.id == public
    {
        return Ok(contact);
    }
    Ok(Contact {
        address: EndpointAddr::new(public),
        nick: format!("@{username}"),
    })
}

fn fetch_account(relays: &[String], username: &str) -> Result<Option<(PublicKey, Option<String>)>> {
    let d_tag = format!("janjinha:user:{username}");
    let events = nostr::block_on(nostr::query(relays, &d_tag, 10))??;
    let mut valid = Vec::new();
    for ev in events {
        let Ok(reg) = serde_json::from_str::<Registration>(&ev.content) else {
            continue;
        };
        let Ok(public) = verify_registration(&reg, username) else {
            continue;
        };
        valid.push((reg.timestamp, public, reg.endpoint_hint));
    }
    valid.sort_by_key(|(ts, _, _)| *ts);
    Ok(valid.into_iter().next().map(|(_, pk, hint)| (pk, hint)))
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(result, "{byte:02x}");
    }
    result
}

fn decode_hex<const N: usize>(value: &str) -> Result<[u8; N]> {
    ensure!(
        value.len() == N * 2 && value.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "O diretório retornou um valor hexadecimal inválido."
    );
    let mut result = [0; N];
    for (index, byte) in result.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)?;
    }
    Ok(result)
}

fn public_key(value: &str) -> Result<PublicKey> {
    Ok(PublicKey::from_bytes(&decode_hex::<32>(value)?)?)
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InviteRegistration {
    keyword: String,
    room_tag: String,
    encrypted_invite: String,
}

#[derive(Serialize, Deserialize)]
struct InvitePayload {
    link: String,
    expires: i64,
}

pub fn create_invite(link: &str) -> Result<String> {
    let mut random = [0u8; KEYWORD_LENGTH];
    random_bytes(&mut random)?;
    let keyword: String = random
        .into_iter()
        .map(|byte| KEYWORD_ALPHABET[(byte & 31) as usize] as char)
        .collect();
    let now = chrono::Utc::now().timestamp();
    let expires = now + INVITE_TTL_SECONDS;
    let payload = InvitePayload {
        link: link.to_owned(),
        expires,
    };
    let token = invite_token(&keyword);
    let publication = InviteRegistration {
        keyword: token.clone(),
        room_tag: room_tag(&keyword),
        encrypted_invite: encrypt_invite(&keyword, &payload)?,
    };
    let nostr_key = nostr::random_signing_key()?;
    let event = nostr::Event::signed(
        &nostr_key,
        nostr::KIND_APP_DATA,
        vec![
            vec!["d".into(), format!("janjinha:invite:{token}")],
            vec!["expiration".into(), expires.to_string()],
        ],
        serde_json::to_string(&publication)?,
        now,
    )?;
    nostr::block_on(nostr::publish(&write_relays(), &event))??;
    Ok(keyword
        .as_bytes()
        .chunks(6)
        .map(|part| String::from_utf8_lossy(part))
        .collect::<Vec<_>>()
        .join("-"))
}

pub fn resolve_invite(input: &str) -> Result<String> {
    let keyword: String = input
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|&ch| ch != '-')
        .collect();
    ensure!(
        keyword.len() == KEYWORD_LENGTH
            && keyword.bytes().all(|byte| KEYWORD_ALPHABET.contains(&byte)),
        "Cole uma palavra-chave, um link completo do Janjinha ou abra uma sala recente."
    );
    let token = invite_token(&keyword);
    let d_tag = format!("janjinha:invite:{token}");
    let mut events = nostr::block_on(nostr::query(&read_relays(), &d_tag, 3))??;
    events.sort_by_key(|ev| std::cmp::Reverse(ev.created_at));
    let expected_tag = room_tag(&keyword);
    for ev in events {
        let Ok(item) = serde_json::from_str::<InviteRegistration>(&ev.content) else {
            continue;
        };
        if item.keyword == token && item.room_tag == expected_tag {
            return decrypt_invite(
                &keyword,
                &item.encrypted_invite,
                chrono::Utc::now().timestamp(),
            );
        }
    }
    bail!("Convite não encontrado ou expirado na rede Nostr.")
}

fn encrypt_invite(keyword: &str, payload: &InvitePayload) -> Result<String> {
    let mut nonce = [0; 12];
    random_bytes(&mut nonce)?;
    let key = invite_key(keyword)?;
    let mut ciphertext = serde_json::to_vec(payload)?;
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(INVITE_DOMAIN),
        &mut ciphertext,
    )
    .map_err(|_| anyhow!("Não foi possível criptografar o convite."))?;
    Ok(BASE64.encode([nonce.as_slice(), &ciphertext].concat()))
}

fn decrypt_invite(keyword: &str, encrypted: &str, now: i64) -> Result<String> {
    let sealed = BASE64.decode(encrypted)?;
    let (nonce, ciphertext) = sealed
        .split_at_checked(12)
        .context("Convite criptografado incompleto.")?;
    let nonce =
        aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow!("Convite inválido."))?;
    let mut ciphertext = ciphertext.to_vec();
    let plaintext = invite_key(keyword)?
        .open_in_place(nonce, aead::Aad::from(INVITE_DOMAIN), &mut ciphertext)
        .map_err(|_| anyhow!("O convite foi adulterado ou a palavra-chave está errada."))?;
    let payload: InvitePayload = serde_json::from_slice(plaintext)?;
    ensure!(payload.expires > now, "A palavra-chave expirou.");
    ensure!(
        crate::room::is_invite(&payload.link),
        "O convite não aponta para uma sala do Janjinha."
    );
    Ok(payload.link)
}

pub fn random_bytes(bytes: &mut [u8]) -> Result<()> {
    SystemRandom::new()
        .fill(bytes)
        .map_err(|_| anyhow!("Não foi possível gerar dados aleatórios."))
}

fn invite_key(keyword: &str) -> Result<aead::LessSafeKey> {
    let key = blake3::derive_key("Janjinha room invite encryption v1", keyword.as_bytes());
    aead::UnboundKey::new(&aead::AES_256_GCM, &key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| anyhow!("Chave do convite inválida."))
}

fn invite_token(keyword: &str) -> String {
    hex(&blake3::derive_key("Janjinha room invite lookup v1", keyword.as_bytes())[..20])
}

fn room_tag(keyword: &str) -> String {
    hex(&blake3::derive_key("Janjinha room invite tag v1", keyword.as_bytes())[..16])
}

static SAVED_ENDPOINT: RwLock<Option<String>> = RwLock::new(None);

pub fn set_saved_endpoint(value: Option<String>) {
    if let Ok(mut saved) = SAVED_ENDPOINT.write() {
        *saved = value;
    }
}

pub fn validate_endpoint(value: &str) -> Result<url::Url> {
    let url = url::Url::parse(value.trim())?;
    ensure!(
        matches!(url.scheme(), "wss" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "Informe um relay Nostr válido (wss://...)."
    );
    Ok(url)
}

fn write_relays() -> Vec<String> {
    relays_with_defaults(nostr::WRITE_RELAYS)
}

fn read_relays() -> Vec<String> {
    relays_with_defaults(nostr::READ_RELAYS)
}

fn relays_with_defaults(defaults: &[&str]) -> Vec<String> {
    let mut list: Vec<String> = Vec::new();
    let custom = std::env::var("JANJINHA_NOSTR_RELAY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| SAVED_ENDPOINT.read().ok().and_then(|v| v.clone()));
    if let Some(raw) = custom {
        if let Ok(url) = validate_endpoint(&raw) {
            if url.scheme() == "wss" {
                list.push(url.to_string());
            }
        }
    }
    for &relay in defaults {
        if !list.iter().any(|existing| existing == relay) {
            list.push(relay.to_owned());
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registration_uses_the_official_signature_and_milliseconds() -> Result<()> {
        let key = SecretKey::generate();
        let timestamp = 1_700_000_000_000;
        let registration = registration("bia.02", &key, timestamp);
        let data = serde_json::to_value(&registration)?;
        assert_eq!(data["timestamp"], timestamp);
        assert!(data["endpointHint"].is_null());
        let message = format!(
            "register_user:bia.02:{}:{timestamp}",
            registration.public_key
        );
        let signature = iroh::Signature::from_bytes(&decode_hex::<64>(&registration.signature)?);
        public_key(&registration.public_key)?.verify(message.as_bytes(), &signature)?;
        assert_eq!(username("@0.Bia")?, "0.bia");
        assert_eq!(invite_token("segredo").len(), 40);
        Ok(())
    }

    #[test]
    fn a_keyword_authenticates_invite_and_expiration() -> Result<()> {
        let keyword = "abcdefghijkmnpqrstuvwxyz";
        let payload = InvitePayload {
            link: "janjinha://sala/2/test".into(),
            expires: 940,
        };
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert_eq!(decrypt_invite(keyword, &encrypted, 939)?, payload.link);
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert!(decrypt_invite(keyword, &encrypted, 940).is_err());
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert!(decrypt_invite("senha-errada", &encrypted, 1).is_err());
        Ok(())
    }
}
