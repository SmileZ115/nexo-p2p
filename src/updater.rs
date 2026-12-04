use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use ring::digest::{Context as DigestContext, SHA256};
use serde::Deserialize;
use ureq::tls::{RootCerts, TlsConfig};
use url::{Host, Url};

const DEFAULT_RELEASE_API: &str = "https://api.github.com/repos/SmileZ115/nexo-p2p/releases/latest";
const METADATA_LIMIT: u64 = 512 * 1024;
const CHECKSUM_LIMIT: u64 = 64 * 1024;
const DOWNLOAD_LIMIT: u64 = 250 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub html_url: String,
    pub download_url: Option<String>,
    pub expected_sha256: Option<String>,
    pub size_bytes: Option<u64>,
    pub can_self_update: bool,
}

#[derive(Debug, Default)]
pub struct DownloadProgress {
    downloaded: AtomicU64,
    total: AtomicU64,
}

impl DownloadProgress {
    pub fn reset(&self, total: u64) {
        self.downloaded.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn add(&self, bytes: u64) {
        self.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> (u64, u64) {
        (
            self.downloaded.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
        )
    }

    pub fn fraction(&self) -> Option<f32> {
        let (done, total) = self.snapshot();
        if total == 0 {
            None
        } else {
            Some((done as f64 / total as f64).clamp(0.0, 1.0) as f32)
        }
    }
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn api_url() -> Result<Url> {
    let override_url = std::env::var("UPDATE_RELEASE_URL").ok();
    let raw = override_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_RELEASE_API);
    validate_https_url(raw)
}

fn validate_https_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|_| anyhow!("Endereço de atualização inválido."))?;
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
            && url.password().is_none(),
        "Endereço de atualização inseguro."
    );
    Ok(url)
}

fn http_agent(timeout: Duration, max_redirects: u32) -> ureq::Agent {
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .max_redirects(max_redirects)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .build()
        .into()
}

pub fn check() -> Result<Option<UpdateInfo>> {
    let url = api_url()?;
    let agent = http_agent(Duration::from_secs(15), 4);
    let mut response = agent
        .get(url.as_str())
        .header("Accept", "application/vnd.github+json")
        .header(
            "User-Agent",
            concat!("Janjinha/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .context("Não foi possível consultar atualizações")?;
    let status = response.status().as_u16();
    ensure!(
        (200..300).contains(&status),
        "GitHub retornou HTTP {status} ao verificar atualizações"
    );
    let body = response
        .body_mut()
        .with_config()
        .limit(METADATA_LIMIT)
        .read_to_string()
        .context("Resposta inválida ao verificar atualizações")?;
    let release: GithubRelease =
        serde_json::from_str(&body).context("JSON inválido da release do GitHub")?;

    let Some((remote, asset)) =
        offered_update(&release, env!("CARGO_PKG_VERSION"), platform_asset_suffix())?
    else {
        return Ok(None);
    };

    let expected_sha256 = if let Some(asset) = asset {
        fetch_expected_sha256(&agent, &release.assets, &asset.name).ok().flatten()
    } else {
        None
    };

    let can_self_update = asset.is_some() && self_update_supported();
    Ok(Some(UpdateInfo {
        version: format!("{}.{}.{}", remote.0, remote.1, remote.2),
        html_url: release.html_url.clone(),
        download_url: asset.map(|item| item.browser_download_url.clone()),
        expected_sha256,
        size_bytes: asset.map(|item| item.size).filter(|&size| size > 0),
        can_self_update,
    }))
}

/// The newer version a release offers and its installer for this system
/// (`suffix`), or `None` when the release is not newer than `current`.
fn offered_update<'a>(
    release: &'a GithubRelease,
    current: &str,
    suffix: Option<&str>,
) -> Result<Option<((u32, u32, u32), Option<&'a GithubAsset>)>> {
    let remote = parse_semver(&release.tag_name)
        .ok_or_else(|| anyhow!("Versão remota inválida: {}", release.tag_name))?;
    let current = parse_semver(current).ok_or_else(|| anyhow!("Versão local inválida"))?;
    if remote <= current {
        return Ok(None);
    }
    let Some(suffix) = suffix else {
        return Ok(Some((remote, None)));
    };
    let (major, minor, patch) = remote;
    let expected = format!("Janjinha-{major}.{minor}.{patch}{suffix}");
    if let Some(asset) = release.assets.iter().find(|item| item.name == expected) {
        return Ok(Some((remote, Some(asset))));
    }
    // A release tagged on an older commit carries an older build: installing
    // it brings this version back, which offers the same update forever.
    if let Some(other) = release.assets.iter().find(|item| item.name.ends_with(suffix)) {
        bail!(
            "a release {} traz {}, não a versão {major}.{minor}.{patch}",
            release.tag_name,
            other.name
        );
    }
    Ok(Some((remote, None)))
}

fn fetch_expected_sha256(
    agent: &ureq::Agent,
    assets: &[GithubAsset],
    target_name: &str,
) -> Result<Option<String>> {
    let Some(sums) = assets.iter().find(|item| item.name == "SHA256SUMS.txt") else {
        return Ok(None);
    };
    let url = validate_https_url(&sums.browser_download_url)?;
    let mut response = agent
        .get(url.as_str())
        .header(
            "User-Agent",
            concat!("Janjinha/", env!("CARGO_PKG_VERSION")),
        )
        .call()?;
    if !(200..300).contains(&response.status().as_u16()) {
        return Ok(None);
    }
    let text = response
        .body_mut()
        .with_config()
        .limit(CHECKSUM_LIMIT)
        .read_to_string()?;
    Ok(parse_sha256sums(&text, target_name))
}

pub fn download_and_install(info: &UpdateInfo, progress: &DownloadProgress) -> Result<()> {
    let download_url = info
        .download_url
        .as_deref()
        .ok_or_else(|| anyhow!("Arquivo de atualização indisponível para este sistema."))?;
    let url = validate_https_url(download_url)?;

    #[cfg(windows)]
    {
        install_windows(info, &url, progress)
    }
    #[cfg(target_os = "linux")]
    {
        install_linux_appimage(info, &url, progress)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (url, progress);
        bail!("Atualização automática não suportada neste sistema.")
    }
}

fn download_verified(
    url: &Url,
    destination: &Path,
    expected_sha256: Option<&str>,
    expected_size: Option<u64>,
    progress: &DownloadProgress,
) -> Result<()> {
    let agent = http_agent(Duration::from_secs(300), 8);
    let mut response = agent
        .get(url.as_str())
        .header(
            "User-Agent",
            concat!("Janjinha/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .context("Falha ao baixar a atualização")?;
    let status = response.status().as_u16();
    ensure!(
        (200..300).contains(&status),
        "Falha ao baixar a atualização (HTTP {status})."
    );

    let header_len = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let total = header_len.or(expected_size).unwrap_or(0);
    progress.reset(total);

    let mut file = File::create(destination).context("Falha ao criar arquivo temporário")?;
    let mut reader = response.body_mut().as_reader();
    let mut hasher = DigestContext::new(&SHA256);
    let mut buffer = [0u8; 64 * 1024];
    let mut written: u64 = 0;

    let result = (|| -> Result<()> {
        loop {
            let read = reader
                .read(&mut buffer)
                .context("Conexão interrompida durante o download")?;
            if read == 0 {
                break;
            }
            written += read as u64;
            ensure!(
                written <= DOWNLOAD_LIMIT,
                "Arquivo de atualização excedeu o tamanho máximo permitido."
            );
            file.write_all(&buffer[..read])
                .context("Falha ao gravar arquivo de atualização")?;
            hasher.update(&buffer[..read]);
            progress.add(read as u64);
        }
        file.flush()?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(destination);
        return result;
    }
    drop(file);

    let digest = hex_lower(hasher.finish().as_ref());
    if let Some(expected) = expected_sha256 {
        if !digest.eq_ignore_ascii_case(expected.trim()) {
            let _ = fs::remove_file(destination);
            bail!("Falha na verificação de integridade (SHA-256) da atualização.");
        }
    }
    Ok(())
}

#[cfg(windows)]
fn install_windows(info: &UpdateInfo, url: &Url, progress: &DownloadProgress) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let setup_path = std::env::temp_dir().join(format!(
        "Janjinha-update-{}-{}.exe",
        info.version,
        uuid::Uuid::new_v4().simple()
    ));
    download_verified(
        url,
        &setup_path,
        info.expected_sha256.as_deref(),
        info.size_bytes,
        progress,
    )?;

    let current_exe = std::env::current_exe()
        .ok()
        .map(|path| path.to_string_lossy().replace('\'', "''"));
    let escaped = setup_path.to_string_lossy().replace('\'', "''");
    let relaunch = current_exe.map_or_else(String::new, |exe| {
        format!(
            "if ($p -and $p.ExitCode -eq 0 -and (Test-Path -LiteralPath '{exe}')) {{ \
               Start-Process -FilePath '{exe}' \
             }}; "
        )
    });
    let script = format!(
        "Start-Sleep -Seconds 2; \
         $p = Start-Process -FilePath '{escaped}' -ArgumentList '/S' -PassThru -Wait; \
         Remove-Item -LiteralPath '{escaped}' -Force -ErrorAction SilentlyContinue; \
         {relaunch}"
    );
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .context("Falha ao iniciar o instalador da atualização")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_linux_appimage(info: &UpdateInfo, url: &Url, progress: &DownloadProgress) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let appimage = current_appimage_path()
        .ok_or_else(|| anyhow!("Atualização automática disponível apenas ao executar via AppImage."))?;
    let parent = appimage
        .parent()
        .ok_or_else(|| anyhow!("Diretório do AppImage inválido."))?;
    let part_path = parent.join(format!(
        ".Janjinha-update-{}-{}.AppImage.part",
        info.version,
        uuid::Uuid::new_v4().simple()
    ));

    download_verified(
        url,
        &part_path,
        info.expected_sha256.as_deref(),
        info.size_bytes,
        progress,
    )?;

    fs::set_permissions(&part_path, fs::Permissions::from_mode(0o755))
        .context("Falha ao tornar o novo AppImage executável")?;
    fs::rename(&part_path, &appimage).context("Falha ao substituir o AppImage atual")?;

    let mut command = Command::new(&appimage);
    for key in ["APPIMAGE", "APPDIR", "OWD", "ARGV0"] {
        command.env_remove(key);
    }
    command
        .spawn()
        .context("Atualização aplicada, mas falhou ao reabrir o Janjinha")?;
    Ok(())
}

pub fn open_release_page(url: &str) {
    let Ok(parsed) = validate_https_url(url) else {
        return;
    };
    #[cfg(windows)]
    {
        let _ = Command::new("cmd")
            .args(["/C", "start", "", parsed.as_str()])
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = Command::new("xdg-open").arg(parsed.as_str()).spawn();
    }
}

fn platform_asset_suffix() -> Option<&'static str> {
    if cfg!(windows) {
        Some("-Windows-x64-Setup.exe")
    } else if cfg!(target_os = "linux") {
        Some("-linux-x86_64.AppImage")
    } else {
        None
    }
}

fn self_update_supported() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        current_appimage_path().is_some()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn current_appimage_path() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let trimmed = raw.trim().strip_prefix('v').unwrap_or(raw.trim());
    let core = trimmed.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

fn parse_sha256sums(contents: &str, target_name: &str) -> Option<String> {
    for line in contents.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        let name = name.trim_start_matches('*');
        if name == target_name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_semver_handles_v_prefix_and_prerelease() {
        assert_eq!(parse_semver("v0.21.3"), Some((0, 21, 3)));
        assert_eq!(parse_semver("0.21.2"), Some((0, 21, 2)));
        assert_eq!(parse_semver("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert!(parse_semver("v0.21.3") > parse_semver("0.21.2"));
        assert!(parse_semver("v0.21.2") <= parse_semver("0.21.2"));
        assert_eq!(parse_semver("invalid"), None);
    }

    #[test]
    fn parse_sha256sums_finds_matching_file() {
        let hash_linux = "a".repeat(64);
        let hash_win = "b".repeat(64);
        let text = format!(
            "{hash_linux}  Janjinha-0.21.3-linux-x86_64.AppImage\n\
             {hash_win}  Janjinha-0.21.3-Windows-x64-Setup.exe\n"
        );
        assert_eq!(
            parse_sha256sums(&text, "Janjinha-0.21.3-Windows-x64-Setup.exe"),
            Some(hash_win)
        );
        assert_eq!(
            parse_sha256sums(&text, "Janjinha-0.21.3-linux-x86_64.AppImage"),
            Some(hash_linux)
        );
        assert_eq!(parse_sha256sums(&text, "outro.exe"), None);
    }

    fn release(tag: &str, assets: &[&str]) -> GithubRelease {
        GithubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/SmileZ115/nexo-p2p/releases/tag/{tag}"),
            assets: assets
                .iter()
                .map(|name| GithubAsset {
                    name: (*name).into(),
                    browser_download_url: format!("https://github.com/download/{name}"),
                    size: 1,
                })
                .collect(),
        }
    }

    const WINDOWS: Option<&str> = Some("-Windows-x64-Setup.exe");

    #[test]
    fn a_newer_release_offers_the_installer_built_for_its_version() {
        let release = release(
            "v0.22.17",
            &[
                "Janjinha-0.22.17-linux-x86_64.AppImage",
                "Janjinha-0.22.17-Windows-x64-Setup.exe",
                "SHA256SUMS.txt",
            ],
        );
        let (version, asset) = offered_update(&release, "0.22.16", WINDOWS)
            .unwrap()
            .expect("a newer release is offered");
        assert_eq!(version, (0, 22, 17));
        assert_eq!(asset.unwrap().name, "Janjinha-0.22.17-Windows-x64-Setup.exe");
    }

    #[test]
    fn a_release_that_is_not_newer_is_not_offered() {
        let release = release("v0.22.16", &["Janjinha-0.22.16-Windows-x64-Setup.exe"]);
        assert!(offered_update(&release, "0.22.16", WINDOWS).unwrap().is_none());
        assert!(offered_update(&release, "0.22.17", WINDOWS).unwrap().is_none());
    }

    // v0.22.16 was tagged on the 0.22.14 commit: its Setup.exe installed
    // 0.22.14 again, which saw v0.22.16 and offered it again, forever.
    #[test]
    fn a_release_carrying_another_versions_installer_is_refused() {
        let release = release(
            "v0.22.16",
            &[
                "Janjinha-0.22.14-linux-x86_64.AppImage",
                "Janjinha-0.22.14-Windows-x64-Setup.exe",
                "SHA256SUMS.txt",
            ],
        );
        let error = offered_update(&release, "0.22.14", WINDOWS).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("v0.22.16"), "{message}");
        assert!(message.contains("Janjinha-0.22.14-Windows-x64-Setup.exe"), "{message}");
    }

    #[test]
    fn a_release_without_an_installer_for_this_system_is_offered_as_a_page() {
        let release = release("v0.22.17", &["Janjinha-0.22.17-linux-x86_64.AppImage"]);
        let (version, asset) = offered_update(&release, "0.22.16", WINDOWS)
            .unwrap()
            .expect("a newer release is offered");
        assert_eq!(version, (0, 22, 17));
        assert!(asset.is_none());
        let (_, asset) = offered_update(&release, "0.22.16", None).unwrap().unwrap();
        assert!(asset.is_none());
    }
}
