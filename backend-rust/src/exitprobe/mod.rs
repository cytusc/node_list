//! Exit IP echo, performed through the same validated proxy used for liveness.
use std::net::IpAddr;
use std::time::{Duration, Instant};

use chrono::Utc;

use crate::kernel;

pub fn endpoints_from_env() -> Vec<String> {
    crate::config::var("EXIT_ECHO_ENDPOINTS")
        .map(|raw| {
            raw.split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "https://api.ipify.org".into(),
                "https://checkip.amazonaws.com".into(),
                "https://icanhazip.com".into(),
            ]
        })
}

#[derive(Clone, Default, Debug)]
pub struct ProbeResult {
    pub ip: String,
    pub endpoint: String,
    pub error: String,
    pub checked_at: String,
    pub probe_millis: i64,
}

pub fn public_ip(raw: &str) -> Option<IpAddr> {
    let ip: IpAddr = raw.trim().parse().ok()?;
    let allowed = match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_multicast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !in_v4(v4, [100, 64, 0, 0], 10)
                && !in_v4(v4, [192, 0, 0, 0], 24)
                && !in_v4(v4, [198, 18, 0, 0], 15)
                && !in_v4(v4, [198, 51, 100, 0], 24)
                && !in_v4(v4, [203, 0, 113, 0], 24)
                && !in_v4(v4, [240, 0, 0, 0], 4)
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_unique_local()
                && !v6.is_unicast_link_local()
                && !v6.is_multicast()
                && v6.to_ipv4_mapped().is_none()
                && !(v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8)
        }
    };
    allowed.then_some(ip)
}

fn in_v4(ip: std::net::Ipv4Addr, base: [u8; 4], bits: u32) -> bool {
    let mask = if bits == 0 {
        0
    } else {
        u32::MAX << (32 - bits)
    };
    let ip_num = u32::from(ip);
    let base_num = u32::from(std::net::Ipv4Addr::from(base));
    (ip_num & mask) == (base_num & mask)
}

async fn echo(client: &reqwest::Client, endpoint: &str) -> Option<String> {
    let mut response = client.get(endpoint).send().await.ok()?;
    if !response.status().is_success() || response.content_length().is_some_and(|size| size > 128) {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > 128 {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&body);
    public_ip(text.trim()).map(|ip| ip.to_string())
}

pub async fn probe_one(proxy_url: &str, endpoints: &[String], timeout: Duration) -> ProbeResult {
    let started = Instant::now();
    let mut result = ProbeResult {
        checked_at: Utc::now().to_rfc3339(),
        probe_millis: 0,
        ..Default::default()
    };
    let client = match kernel::build_client(proxy_url, timeout).await {
        Ok(client) => client,
        Err(err) => {
            result.error = err;
            result.probe_millis = started.elapsed().as_millis() as i64;
            return result;
        }
    };
    for endpoint in endpoints {
        let remain = timeout.saturating_sub(started.elapsed());
        if remain.is_zero() {
            break;
        }
        match tokio::time::timeout(remain.min(Duration::from_secs(5)), echo(&client, endpoint))
            .await
        {
            Ok(Some(ip)) => {
                result.ip = ip;
                result.endpoint = endpoint.clone();
                result.checked_at = Utc::now().to_rfc3339();
                result.probe_millis = started.elapsed().as_millis() as i64;
                return result;
            }
            _ => continue,
        }
    }
    result.error = "echo_failed".into();
    result.checked_at = Utc::now().to_rfc3339();
    result.probe_millis = started.elapsed().as_millis() as i64;
    result
}
