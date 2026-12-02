//! The quality controller lives in `janjinha-core` so it can be tested without
//! GStreamer; this module re-exports it and keeps the network-bound upload probe.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};

pub use janjinha_core::quality::*;

pub fn measure_upload() -> Result<u32> {
    const ENDPOINT: &str = "https://speed.cloudflare.com/__up";
    use ureq::tls::{RootCerts, TlsConfig};

    let tls = TlsConfig::builder()
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    let config = ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let agent: ureq::Agent = config.into();
    let measure = |size| -> Result<f64> {
        let data = vec![0u8; size];
        let start = Instant::now();
        let mut response = agent
            .post(ENDPOINT)
            .header("Content-Type", "application/octet-stream")
            .send(data.as_slice())
            .context("O teste público de upload não respondeu.")?;
        response
            .body_mut()
            .with_config()
            .limit(4_096)
            .read_to_vec()?;
        Ok(size as f64 * 8.0 / start.elapsed().as_secs_f64().max(0.001) / 1000.0)
    };
    let _ = measure(16 * 1024)?;
    let first = measure(512 * 1024)?;
    let kbps = if first > 6000.0 {
        measure(2 * 1024 * 1024).unwrap_or(first)
    } else {
        first
    };
    Ok((kbps.round() as u32).clamp(1, 1_000_000))
}
