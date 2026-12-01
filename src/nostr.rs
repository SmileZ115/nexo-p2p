use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, ensure};
use futures_util::{SinkExt, StreamExt};
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{runtime::Handle, task::JoinSet, time::timeout};
use tokio_tungstenite::{connect_async, tungstenite::Message};

use crate::diagnostics::Diagnostics;

pub const WRITE_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://offchain.pub",
];

pub const READ_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://offchain.pub",
    "wss://relay.primal.net",
];

pub const KIND_APP_DATA: u16 = 30078;
const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RELAY_BACKOFF_SECS: u64 = 120;

static RUNTIME: OnceLock<Handle> = OnceLock::new();
static RELAY_HEALTH: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();

fn relay_health() -> &'static Mutex<HashMap<String, (u32, Instant)>> {
    RELAY_HEALTH.get_or_init(|| Mutex::new(HashMap::new()))
}

fn active_relays(relays: &[String]) -> Vec<String> {
    let now = Instant::now();
    let Ok(mut map) = relay_health().lock() else {
        return relays.to_vec();
    };
    let available: Vec<String> = relays
        .iter()
        .filter(|r| map.get(*r).is_none_or(|(_, until)| now >= *until))
        .cloned()
        .collect();
    if available.is_empty() {
        // Todos os relays entraram em backoff; limpa para tentar novamente.
        for r in relays {
            map.remove(r);
        }
        relays.to_vec()
    } else {
        available
    }
}

fn mark_relay_failed(relay: &str) {
    if let Ok(mut map) = relay_health().lock() {
        let fails = map.get(relay).map_or(1, |(n, _)| n.saturating_add(1));
        let secs = (5u64 << (fails - 1).min(5)).min(MAX_RELAY_BACKOFF_SECS);
        map.insert(relay.to_owned(), (fails, Instant::now() + Duration::from_secs(secs)));
    }
}

fn mark_relay_ok(relay: &str) {
    if let Ok(mut map) = relay_health().lock() {
        map.remove(relay);
    }
}

pub fn init_runtime(handle: Handle) {
    let _ = RUNTIME.set(handle);
}

pub fn block_on<F: std::future::Future>(fut: F) -> Result<F::Output> {
    if let Some(handle) = RUNTIME.get() {
        return Ok(handle.block_on(fut));
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(rt.block_on(fut))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: i64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

impl Event {
    pub fn signed(
        key: &SigningKey,
        kind: u16,
        tags: Vec<Vec<String>>,
        content: String,
        created_at: i64,
    ) -> Result<Self> {
        let pubkey = hex_lower(&key.verifying_key().to_bytes());
        let id_bytes = event_hash(&pubkey, created_at, kind, &tags, &content)?;
        let id = hex_lower(&id_bytes);
        let mut aux = [0u8; 32];
        crate::directory::random_bytes(&mut aux)?;
        let sig: Signature = key
            .sign_raw(&id_bytes, &aux)
            .map_err(|_| anyhow!("Falha ao assinar evento Nostr."))?;
        Ok(Self {
            id,
            pubkey,
            created_at,
            kind,
            tags,
            content,
            sig: hex_lower(&sig.to_bytes()),
        })
    }

    pub fn verify(&self) -> Result<()> {
        let pubkey_bytes = decode_hex::<32>(&self.pubkey)?;
        let vk = VerifyingKey::from_bytes(&pubkey_bytes)
            .map_err(|_| anyhow!("Chave pública Nostr inválida."))?;
        let id_bytes = event_hash(&self.pubkey, self.created_at, self.kind, &self.tags, &self.content)?;
        ensure!(
            hex_lower(&id_bytes) == self.id,
            "ID do evento Nostr não confere."
        );
        let sig_bytes = decode_hex::<64>(&self.sig)?;
        let sig = Signature::try_from(sig_bytes.as_slice())
            .map_err(|_| anyhow!("Assinatura Nostr inválida."))?;
        vk.verify_raw(&id_bytes, &sig)
            .map_err(|_| anyhow!("Assinatura Nostr rejeitada."))?;
        Ok(())
    }
}

pub fn random_signing_key() -> Result<SigningKey> {
    let mut seed = [0u8; 32];
    crate::directory::random_bytes(&mut seed)?;
    SigningKey::from_bytes(&seed).map_err(|_| anyhow!("Falha ao gerar chave Nostr."))
}

pub fn derived_signing_key(iroh_secret: &iroh::SecretKey) -> Result<SigningKey> {
    let derived = blake3::derive_key("janjinha/nostr-directory/v1", &iroh_secret.to_bytes());
    SigningKey::from_bytes(&derived).map_err(|_| anyhow!("Falha ao derivar chave Nostr."))
}

fn event_hash(
    pubkey: &str,
    created_at: i64,
    kind: u16,
    tags: &[Vec<String>],
    content: &str,
) -> Result<[u8; 32]> {
    let serialized = serde_json::to_string(&(0u8, pubkey, created_at, kind, tags, content))?;
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    Ok(hasher.finalize().into())
}

fn classify_relay_error(err: &anyhow::Error) -> &'static str {
    let text = err.to_string().to_ascii_lowercase();
    for code in [
        "auth-required",
        "restricted",
        "invalid",
        "rate-limited",
        "blocked",
        "duplicate",
        "pow",
        "notice",
    ] {
        if text.contains(code) {
            return code;
        }
    }
    "err"
}

pub async fn publish(relays: &[String], event: &Event) -> Result<()> {
    publish_with_log(relays, event, None).await
}

pub async fn publish_with_log(
    relays: &[String],
    event: &Event,
    log: Option<&Diagnostics>,
) -> Result<()> {
    let payload = serde_json::to_string(&("EVENT", event))?;
    let event_id = event.id.clone();
    let candidates = active_relays(relays);
    let mut tried = 0usize;
    let mut failed = 0usize;
    let mut latencies = Vec::<String>::new();
    let mut last_err = None;

    for (idx, relay) in candidates.iter().enumerate() {
        tried += 1;
        let t0 = Instant::now();
        match timeout(RELAY_TIMEOUT, publish_one(relay, &payload, &event_id)).await {
            Ok(Ok(())) => {
                let ms = t0.elapsed().as_millis();
                latencies.push(format!("{relay}:{ms}ms:OK"));
                mark_relay_ok(relay);
                if let Some(log) = log {
                    log.info(
                        "nostr_publish",
                        format_args!(
                            "relays_tried={tried} relays_ok=1 relays_failed={failed} published_to=1/{} latency_ms_per_relay={latencies:?}",
                            candidates.len()
                        ),
                    );
                }
                // Replica em background para os demais relays saudáveis sem travar o chamador.
                let rest: Vec<String> = candidates.iter().skip(idx + 1).cloned().collect();
                if !rest.is_empty()
                    && let Some(handle) = RUNTIME.get()
                {
                    let payload = payload.clone();
                    let event_id = event_id.clone();
                    let bg_log = log.cloned();
                    let mut bg_latencies = latencies.clone();
                    let mut bg_ok = 1usize;
                    let mut bg_failed = failed;
                    let total = candidates.len();
                    handle.spawn(async move {
                        for other in rest {
                            let bt0 = Instant::now();
                            match timeout(RELAY_TIMEOUT, publish_one(&other, &payload, &event_id)).await {
                                Ok(Ok(())) => {
                                    bg_ok += 1;
                                    bg_latencies.push(format!("{other}:{}ms:OK", bt0.elapsed().as_millis()));
                                    mark_relay_ok(&other);
                                }
                                Ok(Err(e)) => {
                                    bg_failed += 1;
                                    let code = classify_relay_error(&e);
                                    bg_latencies.push(format!("{other}:{}ms:{code}", bt0.elapsed().as_millis()));
                                    mark_relay_failed(&other);
                                }
                                Err(_) => {
                                    bg_failed += 1;
                                    bg_latencies.push(format!("{other}:{}ms:timeout", bt0.elapsed().as_millis()));
                                    mark_relay_failed(&other);
                                }
                            }
                        }
                        if let Some(log) = bg_log {
                            log.info(
                                "nostr_publish",
                                format_args!(
                                    "relays_tried={total} relays_ok={bg_ok} relays_failed={bg_failed} published_to={bg_ok}/{total} latency_ms_per_relay={bg_latencies:?}"
                                ),
                            );
                        }
                    });
                }
                return Ok(());
            }
            Ok(Err(e)) => {
                failed += 1;
                let code = classify_relay_error(&e);
                latencies.push(format!("{relay}:{}ms:{code}", t0.elapsed().as_millis()));
                mark_relay_failed(relay);
                last_err = Some(e);
            }
            Err(_) => {
                failed += 1;
                latencies.push(format!("{relay}:{}ms:timeout", t0.elapsed().as_millis()));
                mark_relay_failed(relay);
                last_err = Some(anyhow!("Timeout ({}s) no relay {relay}", RELAY_TIMEOUT.as_secs()));
            }
        }
    }

    if let Some(log) = log {
        log.warn(
            "nostr_publish",
            format_args!(
                "relays_tried={tried} relays_ok=0 relays_failed={failed} published_to=0/{tried} latency_ms_per_relay={latencies:?}"
            ),
        );
    }
    Err(anyhow!(
        "{}",
        last_err.map_or_else(
            || "Nenhum relay Nostr respondeu.".to_owned(),
            |e| format!("Falha ao publicar no Nostr: {e:#}")
        )
    ))
}

async fn publish_one(relay: &str, payload: &str, event_id: &str) -> Result<()> {
    let (mut ws, _) = connect_async(relay).await?;
    ws.send(Message::Text(payload.to_owned().into())).await?;
    while let Some(msg) = ws.next().await {
        let Message::Text(text) = msg? else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            continue;
        };
        if arr.first().and_then(|v| v.as_str()) == Some("OK")
            && arr.get(1).and_then(|v| v.as_str()) == Some(event_id)
        {
            let accepted = arr.get(2).and_then(|v| v.as_bool()).unwrap_or(false);
            let _ = ws.close(None).await;
            if accepted {
                return Ok(());
            }
            let reason = arr
                .get(3)
                .and_then(|v| v.as_str())
                .unwrap_or("rejeitado pelo relay");
            return Err(anyhow!("{reason}"));
        }
        if arr.first().and_then(|v| v.as_str()) == Some("AUTH") {
            let _ = ws.close(None).await;
            return Err(anyhow!("auth-required: relay solicitou NIP-42 AUTH"));
        }
        if arr.first().and_then(|v| v.as_str()) == Some("NOTICE") {
            let notice = arr.get(1).and_then(|v| v.as_str()).unwrap_or("notice");
            let _ = ws.close(None).await;
            return Err(anyhow!("notice: {notice}"));
        }
    }
    Err(anyhow!("Relay encerrou antes de confirmar"))
}

pub async fn query(relays: &[String], d_tag: &str, limit: usize) -> Result<Vec<Event>> {
    let filter = serde_json::json!({
        "kinds": [KIND_APP_DATA],
        "#d": [d_tag],
        "limit": limit,
    });
    let sub_id = format!("jnj-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let req = serde_json::to_string(&("REQ", &sub_id, filter))?;
    let mut set = JoinSet::new();
    for relay in active_relays(relays) {
        let req = req.clone();
        let sub_id = sub_id.clone();
        set.spawn(async move {
            match timeout(RELAY_TIMEOUT, query_one(&relay, &sub_id, &req)).await {
                Ok(Ok(list)) => {
                    mark_relay_ok(&relay);
                    list
                }
                _ => {
                    mark_relay_failed(&relay);
                    Vec::new()
                }
            }
        });
    }
    let mut events = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(list) = res {
            for ev in list {
                if ev.verify().is_ok() && !events.iter().any(|e: &Event| e.id == ev.id) {
                    events.push(ev);
                }
            }
        }
    }
    Ok(events)
}

async fn query_one(relay: &str, sub_id: &str, req: &str) -> Result<Vec<Event>> {
    let (mut ws, _) = connect_async(relay).await?;
    ws.send(Message::Text(req.to_owned().into())).await?;
    let mut out = Vec::new();
    while let Some(msg) = ws.next().await {
        let Message::Text(text) = msg? else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(arr) = val.as_array() else {
            continue;
        };
        match arr.first().and_then(|v| v.as_str()) {
            Some("EVENT") if arr.get(1).and_then(|v| v.as_str()) == Some(sub_id) => {
                if let Some(ev) = arr.get(2).and_then(|v| serde_json::from_value::<Event>(v.clone()).ok()) {
                    out.push(ev);
                }
            }
            Some("EOSE") if arr.get(1).and_then(|v| v.as_str()) == Some(sub_id) => {
                let close_req = serde_json::to_string(&("CLOSE", sub_id))?;
                let _ = ws.send(Message::Text(close_req.into())).await;
                let _ = ws.close(None).await;
                break;
            }
            _ => {}
        }
    }
    Ok(out)
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex<const N: usize>(value: &str) -> Result<[u8; N]> {
    ensure!(
        value.len() == N * 2 && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "Hexadecimal inválido."
    );
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&value[i * 2..i * 2 + 2], 16)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nostr_event_signs_and_verifies_schnorr() -> Result<()> {
        let secret = iroh::SecretKey::generate();
        let key = derived_signing_key(&secret)?;
        let ev = Event::signed(
            &key,
            KIND_APP_DATA,
            vec![vec!["d".into(), "janjinha:test".into()]],
            "hello".into(),
            1_700_000_000,
        )?;
        ev.verify()?;
        let mut tampered = ev.clone();
        tampered.content = "evil".into();
        assert!(tampered.verify().is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore]
    async fn nostr_relays_accept_kind_30078_writes() -> Result<()> {
        let key = random_signing_key()?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let ev = Event::signed(
            &key,
            KIND_APP_DATA,
            vec![
                vec!["d".into(), format!("janjinha:probe:{}", uuid::Uuid::new_v4())],
                vec!["expiration".into(), (now + 120).to_string()],
            ],
            "{\"probe\":true}".into(),
            now as i64,
        )?;
        let payload = serde_json::to_string(&("EVENT", &ev))?;
        let mut ok_count = 0usize;
        for &relay in WRITE_RELAYS {
            let t0 = Instant::now();
            match timeout(Duration::from_secs(10), publish_one(relay, &payload, &ev.id)).await {
                Ok(Ok(())) => {
                    ok_count += 1;
                    println!("RELAY_OK {relay} latency_ms={} status=OK", t0.elapsed().as_millis());
                }
                Ok(Err(e)) => {
                    let code = classify_relay_error(&e);
                    println!("RELAY_ERR {relay} latency_ms={} status={code} err={e:#}", t0.elapsed().as_millis());
                }
                Err(_) => {
                    println!("RELAY_TIMEOUT {relay} latency_ms={} status=timeout", t0.elapsed().as_millis());
                }
            }
        }
        // Sonda de diagnóstico no relay.primal.net: kind 1 vs kind 30078.
        let k1 = Event::signed(&key, 1, vec![], "janjinha-probe".into(), now as i64)?;
        let k1_payload = serde_json::to_string(&("EVENT", &k1))?;
        let k1_res = timeout(Duration::from_secs(5), publish_one("wss://relay.primal.net", &k1_payload, &k1.id)).await;
        println!("PRIMAL_KIND1_PROBE {k1_res:?}");
        println!("NOSTR_WRITE_SUMMARY published_to={ok_count}/{}", WRITE_RELAYS.len());
        ensure!(ok_count > 0, "Nenhum relay aceitou escrita kind 30078");
        Ok(())
    }
}
