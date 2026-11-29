use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use iroh::{EndpointAddr, PublicKey, SecretKey};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{fmt::Write, sync::RwLock, time::Duration};

use crate::direct::Contact;

const DEFAULT_ENDPOINT: &str = "https://janjinha-directory.arthuuu.workers.dev";
const INVITE_DOMAIN: &[u8] = b"janjinha/encrypted-room/v1";
const KEYWORD_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const KEYWORD_LENGTH: usize = 24;
const INVITE_TTL_SECONDS: i64 = 15 * 60;
const REGISTER_ROUTE: &str = "v1/users/register";
const USER_LOOKUP_ROUTE: &str = "v1/users/lookup";
const INVITES_ROUTE: &str = "v1/invites";
const INVITE_LOOKUP_ROUTE: &str = "v1/invites/lookup";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Registration<'a> {
    username: &'a str,
    public_key: String,
    timestamp: i64,
    signature: String,
    endpoint_hint: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Account {
    username: String,
    public_key: String,
    endpoint_hint: Option<String>,
}

#[derive(Deserialize)]
struct Registered {
    ok: bool,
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

fn registration<'a>(username: &'a str, secret: &SecretKey, timestamp: i64) -> Registration<'a> {
    let public_key = hex(secret.public().as_bytes());
    let message = format!("register_user:{username}:{public_key}:{timestamp}");
    Registration {
        username,
        public_key,
        timestamp,
        signature: hex(&secret.sign(message.as_bytes()).to_bytes()),
        endpoint_hint: None,
    }
}

pub fn register(input: &str, secret: &SecretKey) -> Result<String> {
    let username = username(input)?;
    let claim = registration(&username, secret, chrono::Utc::now().timestamp_millis());
    let stored: Registered = request(REGISTER_ROUTE, &[], Some(&claim))?;
    ensure!(stored.ok, "O diretório não confirmou o registro.");
    let account = fetch_account(&username)?;
    let public = public_key(&account.public_key)?;
    ensure!(
        account.username == username && public == secret.public(),
        "O diretório retornou outra identidade."
    );
    Ok(username)
}

pub fn lookup(input: &str) -> Result<Contact> {
    let username = username(input)?;
    let user = fetch_account(&username)?;
    ensure!(
        user.username == username,
        "O diretório retornou outro nome de usuário."
    );
    let public = public_key(&user.public_key)?;
    if let Some(hint) = user.endpoint_hint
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

fn fetch_account(username: &str) -> Result<Account> {
    request::<(), Account>(USER_LOOKUP_ROUTE, &[("username", username)], None)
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InviteRegistration<'a> {
    keyword: &'a str,
    room_tag: String,
    encrypted_invite: String,
    ttl_seconds: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredInvite {
    ok: bool,
    keyword: String,
    ttl_seconds: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocatedInvite {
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
    let payload = InvitePayload {
        link: link.to_owned(),
        expires: chrono::Utc::now().timestamp() + INVITE_TTL_SECONDS,
    };
    let token = invite_token(&keyword);
    let publication = InviteRegistration {
        keyword: &token,
        room_tag: room_tag(&keyword),
        encrypted_invite: encrypt_invite(&keyword, &payload)?,
        ttl_seconds: INVITE_TTL_SECONDS,
    };
    let confirmation: StoredInvite = request(INVITES_ROUTE, &[], Some(&publication))?;
    ensure!(
        confirmation.ok
            && confirmation.keyword == token
            && confirmation.ttl_seconds == INVITE_TTL_SECONDS,
        "O diretório não confirmou a validade do convite."
    );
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
    let response: LocatedInvite =
        request::<(), _>(INVITE_LOOKUP_ROUTE, &[("keyword", &token)], None)?;
    ensure!(
        response.keyword == token && response.room_tag == room_tag(&keyword),
        "O diretório retornou outro convite."
    );
    decrypt_invite(
        &keyword,
        &response.encrypted_invite,
        chrono::Utc::now().timestamp(),
    )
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
    let mut url = url::Url::parse(value.trim())?;
    ensure!(
        url.scheme() == "https"
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "O diretório precisa de um endereço HTTPS válido."
    );
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

fn endpoint() -> Result<url::Url> {
    let configured = std::env::var("JANJINHA_DIRECTORY_URL").ok();
    let saved = SAVED_ENDPOINT.read().ok().and_then(|value| value.clone());
    let value = configured
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or(saved.as_deref())
        .or(option_env!("JANJINHA_DIRECTORY_URL"))
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_ENDPOINT);
    validate_endpoint(value)
}

fn request<B: Serialize, T: DeserializeOwned>(
    path: &str,
    query: &[(&str, &str)],
    body: Option<&B>,
) -> Result<T> {
    let mut url = endpoint()?.join(path)?;
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .user_agent(concat!("Janjinha/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .into();
    let incoming = match body {
        Some(body) => agent
            .post(url.as_str())
            .header("Content-Type", "application/json")
            .send(serde_json::to_vec(body)?.as_slice()),
        None => agent.get(url.as_str()).call(),
    };
    let mut response = incoming.map_err(|_| anyhow!("O diretório online não respondeu."))?;
    let status = response.status().as_u16();
    match status {
        200 | 201 => {}
        404 if body.is_some() => bail!(
            "A rota de gravação do diretório está indisponível. Use o link ou o código completo."
        ),
        404 => bail!("Conta ou convite não encontrado. O convite pode ter expirado."),
        409 if path == INVITES_ROUTE => {
            bail!("A palavra-chave já está em uso. Gere outra ou use o link completo.")
        }
        409 => bail!(
            "Este nome de usuário já pertence a uma identidade, ou sua conta já usa outro nome."
        ),
        429 => bail!("O diretório está ocupado. Tente novamente em alguns instantes."),
        _ => bail!("O diretório recusou a operação (HTTP {status})."),
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(24 * 1024)
        .read_to_string()?;
    Ok(serde_json::from_str(&text)?)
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
