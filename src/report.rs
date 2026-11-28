use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::Path,
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use ureq::tls::{RootCerts, TlsConfig};
use url::{Host, Url};

const RESPONSE_LIMIT: u64 = 16 * 1024;
const LOG_BUDGET: usize = 36 * 1024;
const FILE_LIMIT: u64 = 16 * 1024 * 1024;
const DESCRIPTION_HEADER: &str = "\n\n--- Descrição do usuário ---\n";

#[derive(Debug)]
pub struct Submitted {
    pub issue_url: String,
}

#[derive(Serialize)]
struct Report {
    title: String,
    description: String,
    app: &'static str,
    version: &'static str,
    system: System,
    log: String,
}

#[derive(Serialize)]
struct System {
    os: &'static str,
    architecture: &'static str,
    environment: BTreeMap<&'static str, Vec<String>>,
}

#[derive(Deserialize)]
struct Response {
    issue_url: String,
}

fn env_setting(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

fn endpoint() -> Result<Url> {
    let raw = env_setting("REPORT_ENDPOINT_URL")
        .or_else(|| env_setting("JANJINHA_REPORT_API_URL"))
        .or_else(|| option_env!("REPORT_ENDPOINT_URL").map(str::to_owned))
        .or_else(|| option_env!("JANJINHA_REPORT_API_URL").map(str::to_owned))
        .filter(|value| !value.trim().is_empty())
        .context("O endereço de envio precisa ser configurado em REPORT_ENDPOINT_URL.")?;
    validate_endpoint(raw.trim())
}

fn validate_endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!("O endereço de envio é inválido."))?;
    let local = match url.host() {
        Some(Host::Domain(host)) => host == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    ensure!(
        url.host().is_some()
            && (url.scheme() == "https" || (url.scheme() == "http" && local))
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "Use um endereço HTTPS sem credenciais para o envio do relatório."
    );
    Ok(url)
}

pub fn availability() -> Result<()> {
    endpoint().map(|_| ())
}

pub fn submit(description: &str, path: &Path) -> Result<Submitted> {
    let url = endpoint()?;
    let local = read_local(path)?;
    write_description(path, &local, description)?;
    let report = Report::new(description, &local);
    let token = env_setting("JANJINHA_REPORT_API_TOKEN");
    post(&url, token.as_deref(), &report)
}

pub fn save_description(path: &Path, description: &str) -> Result<()> {
    let local = read_local(path)?;
    write_description(path, &local, description)
}

fn read_local(path: &Path) -> Result<String> {
    let mut contents = String::new();
    File::open(path)
        .and_then(|file| file.take(FILE_LIMIT + 1).read_to_string(&mut contents))
        .context("Falha ao ler o relatório local")?;
    ensure!(
        contents.len() as u64 <= FILE_LIMIT,
        "O relatório local é grande demais."
    );
    if let Some(index) = contents.find(DESCRIPTION_HEADER) {
        contents.truncate(index);
    }
    Ok(contents)
}

fn write_description(path: &Path, local: &str, description: &str) -> Result<()> {
    let description = sanitize(description);
    let description = limit_bytes(description.trim(), 6_400);
    let temporary = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options
        .open(&temporary)
        .context("Falha ao preparar a cópia local")?;
    let result = (|| {
        output.write_all(local.as_bytes())?;
        if !description.is_empty() {
            writeln!(output, "{DESCRIPTION_HEADER}{description}")?;
        }
        output.flush()?;
        drop(output);
        fs::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.context("Falha ao atualizar a cópia local do relatório")
}

fn post(url: &Url, token: Option<&str>, report: &Report) -> Result<Submitted> {
    let payload = serde_json::to_vec(report)?;
    ensure!(
        payload.len() < 96 * 1024,
        "Os dados do relatório excederam o limite de envio."
    );
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .into();
    let mut request = agent
        .post(url.as_str())
        .header("Content-Type", "application/json")
        .header(
            "User-Agent",
            concat!("Janjinha/", env!("CARGO_PKG_VERSION")),
        );
    if let Some(token) = token {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    let mut response = request.send(payload.as_slice()).map_err(|_| {
        anyhow!("O serviço de diagnóstico está indisponível ou demorou para responder.")
    })?;
    let status = response.status().as_u16();
    if status == 429 {
        let wait = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .map_or_else(
                || "alguns minutos".into(),
                |seconds| format!("{} minuto(s)", seconds.div_ceil(60)),
            );
        bail!("Limite de envios atingido. Tente novamente em {wait}.");
    }
    ensure!(
        (200..300).contains(&status),
        "O serviço recusou o relatório (HTTP {status})."
    );
    let response = response
        .body_mut()
        .with_config()
        .limit(RESPONSE_LIMIT)
        .read_to_string()
        .context("O serviço retornou uma resposta inválida")?;
    let response: Response = serde_json::from_str(&response)
        .map_err(|_| anyhow!("O serviço não devolveu o link da issue."))?;
    let issue = Url::parse(&response.issue_url).ok().filter(|url| {
        url.scheme() == "https"
            && url.host_str() == Some("github.com")
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    let issue = issue
        .filter(|url| {
            matches!(url.path().split('/').collect::<Vec<_>>().as_slice(),
            ["", owner, repo, "issues", number] if !owner.is_empty() && !repo.is_empty()
                && number.parse::<u64>().is_ok_and(|n| n > 0))
        })
        .context("O serviço devolveu um link de issue inválido.")?;
    Ok(Submitted {
        issue_url: issue.to_string(),
    })
}

impl Report {
    fn new(description: &str, contents: &str) -> Self {
        let contents = sanitize(contents);
        let mut environment = BTreeMap::<_, Vec<_>>::new();
        for line in contents.lines().take(64) {
            let Some((area, detail)) = log_entry(line) else {
                continue;
            };
            let area = match area {
                "app" => "Aplicativo",
                "sistema" => "Sistema",
                "sessão" => "Sessão gráfica",
                "hardware" => "Hardware",
                "ambiente" => "Mídia",
                "plugins" => "Plugins",
                "áudio" => "Áudio",
                "interface" => "Interface",
                _ => continue,
            };
            let entries = environment.entry(area).or_default();
            let detail = limit_bytes(detail, 380);
            if entries.len() < 3 && !entries.iter().any(|entry| entry == detail) {
                entries.push(detail.into());
            }
        }
        let mut used = 0;
        let mut logs = Vec::new();
        for line in contents
            .lines()
            .rev()
            .filter(|line| log_entry(line).is_some())
        {
            let line = limit_bytes(line, 650);
            used += line.len() + 1;
            if used > LOG_BUDGET {
                break;
            }
            logs.push(line);
        }
        logs.reverse();
        let description = sanitize(description);
        Self {
            title: format!("Relatório do Janjinha {}", env!("CARGO_PKG_VERSION")),
            description: limit_bytes(description.trim(), 6_400).into(),
            app: "janjinha",
            version: env!("CARGO_PKG_VERSION"),
            system: System {
                os: std::env::consts::OS,
                architecture: std::env::consts::ARCH,
                environment,
            },
            log: logs.join("\n"),
        }
    }
}

fn log_entry(line: &str) -> Option<(&str, &str)> {
    let (_, rest) = line.split_once(" [")?;
    let (area, detail) = rest.split_once(']')?;
    Some((area, detail.trim()))
}

fn limit_bytes(value: &str, limit: usize) -> &str {
    let mut end = limit.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

pub fn sanitize(value: &str) -> String {
    static PATTERNS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
        [
            (r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|\z)", "[chave omitida]"),
            (r#"(?i)\b(?:bearer|basic)\s+[^\s,;\x22\x27\x60]+"#, "[credencial omitida]"),
            (r#"(?i)\b(?:(?:[a-z0-9_-]+[_-])?(?:token|password|passwd|secret|credential|api[_-]?key)|authorization|senha|ice[-_ ]?pwd|session[_-]?key)\b(?:\x22|\x27)?\s*[:=]\s*(?:\x22[^\x22\r\n]*\x22|\x27[^\x27\r\n]*\x27|[^\s,;|\x22\x27\x60]+)"#, "[credencial omitida]"),
            (r"(?i)\b(?:gh[pousr]_[a-z0-9_]+|github_pat_[a-z0-9_]+|xox[baprs]-[a-z0-9-]+|eyJ[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+)\b", "[token omitido]"),
            (r#"(?i)\b(?:[a-z][a-z0-9+.-]*://|turns?:|stuns?:)[^\s\x22\x27\x60<>]+"#, "[endereço omitido]"),
            (r#"(?m)(^|[\s=:(,|\[\x22\x27\x60])(?:[A-Za-z]:[\\/]|\\\\|~[\\/]|/(?:home|Users|mnt|run/media|media|private|var/home|tmp)/)[^\r\n\x22\x27\x60|<>]*"#, "${1}[caminho omitido]"),
            (r#"(?m)(^|[\s=:(,|\[\x22\x27\x60])/(?:[^\s/\x22\x27\x60|<>]+/)*[^\s/\x22\x27\x60|<>]+"#, "${1}[caminho omitido]"),
            (r"(?i)\b[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}\b", "[e-mail omitido]"),
        ].into_iter().map(|(pattern, replacement)| (Regex::new(pattern).unwrap(), replacement)).collect()
    });
    let mut text: String = value
        .chars()
        .filter(|ch| matches!(ch, '\r' | '\n' | '\t') || !ch.is_control())
        .collect();
    for (pattern, replacement) in PATTERNS.iter() {
        if let std::borrow::Cow::Owned(sanitized) = pattern.replace_all(&text, *replacement) {
            text = sanitized;
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
    };

    #[test]
    fn credentials_paths_and_invites_are_removed_from_description_and_log() {
        let description =
            r#"Falha em "C:\Users\Ana Maria\Downloads\video.mp4". GITHUB_TOKEN="private-value""#;
        let contents = concat!(
            "2026-11-20T14:17:06Z INFO [sistema] SO=Linux · arquitetura=x86_64\n",
            "2026-11-20T14:17:07Z INFO [hardware] Driver /home/ana pessoa/driver.log\n",
            "2026-11-20T14:17:08Z WARN [sala] janjinha://sala/2/invitation-data\n",
            "2026-11-20T14:17:09Z WARN [rede] Authorization: Bearer super-secret-data\n",
            "2026-11-20T14:17:10Z WARN [rede] https://ana:pass@example.com/capture?key=abc\n",
            "2026-11-20T14:17:11Z WARN [config] senha='phrase with spaces' · email=ana@example.com\n",
            "2026-11-20T14:17:12Z WARN [config] github_pat_cannotbeshared\n",
            "2026-11-20T14:17:13Z WARN [webrtc] estado=failed\n",
        );
        let payload = serde_json::to_string(&Report::new(description, contents)).unwrap();
        for secret in [
            "Ana Maria",
            "private-value",
            "ana pessoa",
            "driver.log",
            "invitation-data",
            "super-secret-data",
            "key=abc",
            "example.com",
            "phrase with spaces",
            "cannotbeshared",
        ] {
            assert!(!payload.contains(secret), "dado ainda presente: {secret}");
        }
        assert!(payload.contains("SO=Linux"));
        assert!(payload.contains("estado=failed"));
        assert!(payload.contains("omitido"));
    }

    #[test]
    fn local_copy_replaces_the_description_and_keeps_it_sanitized() -> Result<()> {
        let path = std::env::temp_dir().join(format!("janjinha-test-{}.txt", uuid::Uuid::new_v4()));
        fs::write(&path, "Um evento técnico.")?;
        save_description(&path, "Primeira descrição")?;
        save_description(&path, "Revisão com senha=privada")?;
        let copy = fs::read_to_string(&path)?;
        let local = read_local(&path)?;
        fs::remove_file(path)?;
        assert_eq!(local, "Um evento técnico.");
        assert_eq!(copy.matches(DESCRIPTION_HEADER).count(), 1);
        assert!(copy.contains("Revisão"));
        assert!(!copy.contains("privada") && !copy.contains("Primeira descrição"));
        Ok(())
    }

    #[test]
    fn endpoint_accepts_https_and_loopback_only() {
        assert!(validate_endpoint("https://worker.example/v1/reports").is_ok());
        assert!(validate_endpoint("http://[::1]:8888/v1/reports").is_ok());
        for bad in [
            "http://worker.example/v1/reports",
            "http://localhost.example.com/v1/reports",
            "https://token@worker.example/v1/reports",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn posts_structured_data_without_github_login_and_reads_the_issue_link() -> Result<()> {
        let server = TcpListener::bind("127.0.0.1:0")?;
        let endpoint = validate_endpoint(&format!("http://{}/v1/reports", server.local_addr()?))?;
        let worker = std::thread::spawn(move || {
            let (mut peer, _) = server.accept().unwrap();
            peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = BufReader::new(&mut peer);
            let mut first = String::new();
            input.read_line(&mut first).unwrap();
            assert!(first.starts_with("POST /v1/reports "));
            let headers: Vec<_> = input
                .by_ref()
                .lines()
                .map_while(std::result::Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            assert!(
                !headers
                    .iter()
                    .any(|line| line.to_lowercase().starts_with("authorization:"))
            );
            let len = headers
                .iter()
                .find_map(|line| {
                    line.to_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|value| value.trim().parse::<usize>().ok())
                })
                .unwrap();
            let mut bytes = vec![0; len];
            input.read_exact(&mut bytes).unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(payload["description"], "A tela ficou preta.");
            assert!(payload["system"]["os"].is_string());
            assert!(payload["log"].as_str().unwrap().contains("failed"));
            let body = r#"{"issue_url":"https://github.com/SmileZ115/nexo-p2p/issues/42"}"#;
            write!(peer, "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });
        let result = post(
            &endpoint,
            None,
            &Report::new(
                "A tela ficou preta.",
                "2026-11-20T14:17:12Z WARN [webrtc] estado=failed\n",
            ),
        )?;
        worker.join().unwrap();
        assert!(result.issue_url.ends_with("/issues/42"));
        Ok(())
    }
}
