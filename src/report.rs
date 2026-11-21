use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use ureq::tls::{RootCerts, TlsConfig};

const BUILD_API_URL: Option<&str> = option_env!("JANJINHA_REPORT_API_URL");
const BUILD_API_TOKEN: Option<&str> = option_env!("JANJINHA_REPORT_API_TOKEN");
const RESPONSE_LIMIT: u64 = 16 * 1024;

#[derive(Debug)]
pub struct Submitted {
    pub issue_url: String,
    pub issue_number: Option<u64>,
}

#[derive(Serialize)]
struct Request<'a> {
    title: &'a str,
    body: &'a str,
    app: &'static str,
    version: &'static str,
}

#[derive(Deserialize)]
struct Response {
    issue_url: Option<String>,
    issue_number: Option<u64>,
    error: Option<String>,
}

fn setting(runtime: &str, built: Option<&'static str>) -> Option<String> {
    std::env::var(runtime)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            built
                .map(str::to_owned)
                .filter(|value| !value.trim().is_empty())
        })
}

fn config() -> Option<(String, String)> {
    let url = setting("JANJINHA_REPORT_API_URL", BUILD_API_URL)?;
    let token = setting("JANJINHA_REPORT_API_TOKEN", BUILD_API_TOKEN)?;
    Some((url, token))
}

pub fn configured() -> bool {
    config().is_some()
}

pub fn submit(title: &str, body: &str) -> Result<Submitted> {
    let (url, token) = config().context("O envio anônimo não está configurado nesta versão.")?;
    let local = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
    if !url.starts_with("https://") && !local {
        bail!("O endereço da API de relatos precisa usar HTTPS.");
    }
    if token.len() < 16 {
        bail!("A credencial da API de relatos é inválida.");
    }

    let payload = serde_json::to_vec(&Request {
        title,
        body,
        app: "janjinha",
        version: env!("CARGO_PKG_VERSION"),
    })?;
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(20)))
        .build();
    let agent: ureq::Agent = config.into();
    let mut response = agent
        .post(&url)
        .header("Authorization", &format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .header(
            "User-Agent",
            concat!("Janjinha/", env!("CARGO_PKG_VERSION")),
        )
        .send(payload.as_slice())
        .context("A API de relatos não respondeu")?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let text = response
        .body_mut()
        .with_config()
        .limit(RESPONSE_LIMIT)
        .read_to_string()
        .context("A resposta da API de relatos é inválida")?;
    let response: Response = serde_json::from_str(&text).unwrap_or(Response {
        issue_url: None,
        issue_number: None,
        error: None,
    });
    if status == 429 {
        let wait = retry_after.map_or_else(
            || "alguns minutos".into(),
            |seconds| format!("{} minuto(s)", seconds.div_ceil(60)),
        );
        bail!("Muitos relatos foram enviados deste endereço. Tente novamente em {wait}.");
    }
    if !(200..300).contains(&status) {
        bail!(
            "A API recusou o relatório (HTTP {status}){}",
            response
                .error
                .as_deref()
                .map_or_else(String::new, |error| format!(" · {error}"))
        );
    }
    let issue_url = response
        .issue_url
        .filter(|url| url.starts_with("https://github.com/"))
        .context("A API não devolveu o endereço da issue criada.")?;
    Ok(Submitted {
        issue_url,
        issue_number: response.issue_number,
    })
}
