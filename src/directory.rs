use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as BASE64};
use iroh::{EndpointAddr, PublicKey, SecretKey, Signature};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{sync::RwLock, time::Duration};

use crate::direct::Contact;

const ACCOUNT_DOMAIN: &[u8] = b"janjinha/account/v1\n";
const INVITE_DOMAIN: &[u8] = b"janjinha/encrypted-room/v1";
const KEYWORD_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";
const KEYWORD_LENGTH: usize = 24;
const INVITE_TTL_SECONDS: i64 = 15 * 60;

#[derive(Serialize, Deserialize)]
struct Account {
    username: String,
    nick: String,
    key: String,
    issued: i64,
}

#[derive(Serialize, Deserialize)]
struct Claim {
    payload: String,
    signature: String,
}

pub fn username(value: &str) -> Result<String> {
    let value = value.trim().trim_start_matches('@').to_ascii_lowercase();
    ensure!(
        (3..=24).contains(&value.len())
            && value.as_bytes()[0].is_ascii_lowercase()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'),
        "Use de 3 a 24 caracteres: comece com uma letra e use letras sem acento, números ou sublinhado."
    );
    Ok(value)
}

pub fn register(input: &str, nick: &str, secret: &SecretKey) -> Result<String> {
    let username = username(input)?;
    let account = Account {
        username: username.clone(),
        nick: crate::signal::nickname(nick).context("Escolha um nick antes de criar a conta.")?,
        key: BASE64.encode(secret.public().as_bytes()),
        issued: chrono::Utc::now().timestamp(),
    };
    let payload = serde_json::to_vec(&account)?;
    let message = [ACCOUNT_DOMAIN, payload.as_slice()].concat();
    let claim = Claim {
        payload: BASE64.encode(payload),
        signature: BASE64.encode(secret.sign(&message).to_bytes()),
    };
    let stored: Claim = request("accounts", Some(&claim))?;
    let contact = verify_claim(&username, stored)?;
    ensure!(
        contact.address.id == secret.public(),
        "O diretório retornou outra identidade."
    );
    Ok(username)
}

pub fn lookup(input: &str) -> Result<Contact> {
    let username = username(input)?;
    let claim = request::<(), Claim>(&format!("accounts/{username}"), None)?;
    verify_claim(&username, claim)
}

fn verify_claim(expected: &str, claim: Claim) -> Result<Contact> {
    let payload = BASE64.decode(&claim.payload)?;
    let account: Account = serde_json::from_slice(&payload)?;
    let key = decode_fixed::<32>(&account.key)?;
    let signature = Signature::from_bytes(&decode_fixed::<64>(&claim.signature)?);
    let public = PublicKey::from_bytes(&key)?;
    let message = [ACCOUNT_DOMAIN, payload.as_slice()].concat();
    ensure!(
        account.username == expected && public.verify(&message, &signature).is_ok(),
        "A assinatura da conta retornada é inválida."
    );
    let nick =
        crate::signal::nickname(&account.nick).context("A conta retornou um nick inválido.")?;
    Ok(Contact {
        address: EndpointAddr::new(public),
        nick,
    })
}

fn decode_fixed<const N: usize>(value: &str) -> Result<[u8; N]> {
    BASE64
        .decode(value)?
        .try_into()
        .map_err(|_| anyhow!("Valor criptográfico inválido."))
}

#[derive(Serialize, Deserialize)]
struct EncryptedInvite {
    token: String,
    ciphertext: String,
}

#[derive(Serialize, Deserialize)]
struct InvitePayload {
    link: String,
    expires: i64,
}

#[derive(Deserialize)]
struct StoredInvite {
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
    let encrypted = encrypt_invite(&keyword, &payload)?;
    let confirmation: StoredInvite = request("rooms", Some(&encrypted))?;
    ensure!(
        confirmation.expires > chrono::Utc::now().timestamp(),
        "O diretório retornou um convite já expirado."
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
    let response: EncryptedInvite = request::<(), _>(&format!("rooms/{token}"), None)?;
    ensure!(
        response.token == token,
        "O diretório retornou outro convite."
    );
    decrypt_invite(&keyword, response, chrono::Utc::now().timestamp())
}

fn encrypt_invite(keyword: &str, payload: &InvitePayload) -> Result<EncryptedInvite> {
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
    Ok(EncryptedInvite {
        token: invite_token(keyword),
        ciphertext: BASE64.encode([nonce.as_slice(), &ciphertext].concat()),
    })
}

fn decrypt_invite(keyword: &str, response: EncryptedInvite, now: i64) -> Result<String> {
    let sealed = BASE64.decode(response.ciphertext)?;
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
    BASE64.encode(blake3::derive_key(
        "Janjinha room invite lookup v1",
        keyword.as_bytes(),
    ))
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
        .context(
            "O diretório online não está configurado. Use o código completo ou uma sala recente.",
        )?;
    validate_endpoint(value)
}

fn request<B: Serialize, T: DeserializeOwned>(path: &str, body: Option<&B>) -> Result<T> {
    let url = endpoint()?.join(path)?;
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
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
        404 => bail!("Conta ou convite não encontrado. O convite pode ter expirado."),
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
    fn a_keyword_authenticates_invite_and_expiration() -> Result<()> {
        let keyword = "abcdefghijkmnpqrstuvwxyz";
        let payload = InvitePayload {
            link: "janjinha://sala/2/test".into(),
            expires: 940,
        };
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert_eq!(decrypt_invite(keyword, encrypted, 939)?, payload.link);
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert!(decrypt_invite(keyword, encrypted, 940).is_err());
        let encrypted = encrypt_invite(keyword, &payload)?;
        assert!(decrypt_invite("senha-errada", encrypted, 1).is_err());
        Ok(())
    }
}
