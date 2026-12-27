//! Exit-IP observation for available nodes only.
//!
//! Mirrors `internal/exitprobe`: it never writes availability, connectivity or
//! attributes. One failed echo is an attempt, not a new exit mapping; the last
//! verified result keeps its timestamp until a new observation succeeds.

pub mod store;

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use tokio::sync::Semaphore;

use crate::domain::decode_proxy;
use crate::kernel::{self, Batch, BatchItem, Engine};
use crate::store::{PgPool, PgSettings};

pub struct ExitConfig {
    pub workers: usize,
    pub timeout: Duration,
    pub interval: Duration,
    pub retry: Duration,
    pub poll: Duration,
    pub batch_size: usize,
    pub port_base: u16,
    pub endpoints: Vec<String>,
}

impl ExitConfig {
    pub fn from_env() -> Self {
        let endpoints = crate::config::var("EXIT_ECHO_ENDPOINTS")
            .map(|raw| {
                raw.split(',')
                    .map(|part| part.trim().to_string())
                    .filter(|part| !part.is_empty())
                    .collect()
            })
            .unwrap_or_else(|| {
                vec![
                    "https://api.ipify.org".into(),
                    "https://checkip.amazonaws.com".into(),
                    "https://icanhazip.com".into(),
                ]
            });
        ExitConfig {
            workers: crate::config::var("EXIT_WORKERS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(16usize)
                .clamp(1, 64),
            timeout: Duration::from_secs(
                crate::config::var("EXIT_TIMEOUT_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(15),
            ),
            interval: Duration::from_secs(
                crate::config::var("EXIT_INTERVAL_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(14400),
            ),
            retry: Duration::from_secs(
                crate::config::var("EXIT_RETRY_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(300),
            ),
            poll: Duration::from_secs(
                crate::config::var("EXIT_POLL_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(60),
            ),
            batch_size: crate::config::var("EXIT_BATCH_SIZE")
                .and_then(|v| v.parse().ok())
                .unwrap_or(200usize)
                .clamp(1, 300),
            port_base: crate::config::var("EXIT_PORT_BASE")
                .and_then(|v| v.parse().ok())
                .unwrap_or(24000u16),
            endpoints,
        }
    }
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
    let response = client.get(endpoint).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let body = response.bytes().await.ok()?;
    if body.len() > 128 {
        return None;
    }
    let text = String::from_utf8_lossy(&body);
    public_ip(text.trim()).map(|ip| ip.to_string())
}

async fn probe_one(proxy_url: &str, endpoints: &[String], timeout: Duration) -> ProbeResult {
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
        match tokio::time::timeout(Duration::from_secs(5), echo(&client, endpoint)).await {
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

const DUE_SQL: &str = r#"
SELECT n.identity,n.incarnation,n.digest,n.node FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_exit_attempts a USING(identity)
 WHERE n.available AND (a.identity IS NULL OR a.incarnation<>n.incarnation OR a.digest<>n.digest OR a.next_at<=now())
 ORDER BY coalesce(a.next_at,'-infinity'::timestamptz),n.identity LIMIT $1
"#;

async fn due(pool: &Arc<PgPool>, limit: usize) -> Result<Vec<store::Candidate>, String> {
    let conn = pool.get().await?;
    let rows = conn
        .query(DUE_SQL, &[&(limit as i64)])
        .await
        .map_err(|err| format!("exit due: {err}"))?;
    Ok(rows
        .into_iter()
        .map(|row| store::Candidate {
            identity: row.get(0),
            incarnation: row.get(1),
            digest: row.get(2),
            node: row.get(3),
        })
        .collect())
}

async fn current(
    pool: &Arc<PgPool>,
    candidates: &[store::Candidate],
) -> Result<HashSet<String>, String> {
    let keys: Vec<_> = candidates
        .iter()
        .map(|c| {
            serde_json::json!({
                "identity": c.identity, "incarnation": c.incarnation, "digest": c.digest
            })
        })
        .collect();
    let conn = pool.get().await?;
    let rows = conn
        .query(
            "SELECT n.identity
             FROM jsonb_to_recordset($1::jsonb) k(identity text, incarnation text, digest text)
             JOIN node_explorer_node_registry n USING(identity, incarnation, digest)
             WHERE n.available",
            &[&serde_json::Value::Array(keys)],
        )
        .await
        .map_err(|err| format!("exit current: {err}"))?;
    Ok(rows.into_iter().map(|row| row.get(0)).collect())
}

pub async fn round(
    pool: &Arc<PgPool>,
    owner: &tokio_postgres::Client,
    cfg: &ExitConfig,
    next_port: &mut u16,
) -> Result<(), String> {
    let candidates = due(pool, cfg.batch_size.max(cfg.workers * 8)).await?;
    if candidates.is_empty() {
        return Ok(());
    }
    let mut items = Vec::new();
    let mut meta: HashMap<String, store::Candidate> = HashMap::new();
    let eligible = current(pool, &candidates).await?;
    for candidate in candidates {
        if !eligible.contains(&candidate.identity) {
            continue;
        }
        match decode_proxy(&candidate.node) {
            Ok(proxy) => {
                items.push(BatchItem {
                    identity: candidate.identity.clone(),
                    proxy,
                });
                meta.insert(candidate.identity.clone(), candidate);
            }
            Err(err) => {
                let now = Utc::now();
                let result = ProbeResult {
                    error: "invalid_config".into(),
                    checked_at: now.to_rfc3339(),
                    probe_millis: 0,
                    ..Default::default()
                };
                store::save(
                    owner,
                    &candidate.identity,
                    &candidate.incarnation,
                    &candidate.digest,
                    &result,
                    cfg.retry,
                )
                .await?;
                let _ = err;
            }
        }
    }
    if items.is_empty() {
        return Ok(());
    }

    let base = {
        let start = *next_port;
        *next_port = next_port.saturating_add(items.len() as u16);
        if *next_port > cfg.port_base.saturating_add(3000) {
            *next_port = cfg.port_base;
        }
        start
    };
    let mut batch = match Batch::start(&items, base, Some(Engine::Mihomo)).await {
        Ok(batch) => batch,
        Err(err) => {
            tracing::warn!(error = ?err, "exit kernel failed; marking infrastructure");
            for item in &items {
                let Some(candidate) = meta.get(&item.identity) else {
                    continue;
                };
                let result = ProbeResult {
                    error: "kernel_failed".into(),
                    checked_at: Utc::now().to_rfc3339(),
                    probe_millis: 0,
                    ..Default::default()
                };
                let _ = store::save(
                    owner,
                    &candidate.identity,
                    &candidate.incarnation,
                    &candidate.digest,
                    &result,
                    cfg.retry,
                )
                .await;
            }
            return Ok(());
        }
    };

    let semaphore = Arc::new(Semaphore::new(cfg.workers));
    let mut handles = Vec::new();
    let mut last_heartbeat = Instant::now();
    for (index, item) in items.iter().enumerate() {
        let Some(url) = batch.proxy_url(index) else {
            continue;
        };
        let Ok(permit) = semaphore.clone().acquire_owned().await else {
            break;
        };
        // Keep the status row fresh while a long batch waits for worker slots;
        // the cycle metadata is merged in by store::touch.
        if last_heartbeat.elapsed() >= Duration::from_secs(30) {
            let _ = store::touch(owner).await;
            last_heartbeat = Instant::now();
        }
        let endpoints = cfg.endpoints.clone();
        let timeout = cfg.timeout;
        let identity = item.identity.clone();
        handles.push(tokio::spawn(async move {
            let result = probe_one(&url, &endpoints, timeout).await;
            drop(permit);
            (identity, result)
        }));
    }
    for handle in handles {
        let Ok((identity, result)) = handle.await else {
            continue;
        };
        let Some(candidate) = meta.get(&identity) else {
            continue;
        };
        let delay = if result.error.is_empty() {
            cfg.interval
        } else {
            cfg.retry
        };
        if let Err(err) = store::save(
            owner,
            &identity,
            &candidate.incarnation,
            &candidate.digest,
            &result,
            delay,
        )
        .await
        {
            tracing::warn!(error = %err, identity, "exit save failed");
        }
    }
    batch.kill();
    Ok(())
}

pub async fn run() -> Result<(), String> {
    let cfg = ExitConfig::from_env();
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    crate::store::ensure_schema(&pool).await?;
    let owner = store::acquire(&pool).await?;
    let mut next_port = cfg.port_base;
    tracing::info!(
        workers = cfg.workers,
        batch = cfg.batch_size,
        "node-exit started"
    );
    loop {
        let heavy = match pool.acquire_heavy("node-exit-heavy").await {
            Ok(Some(client)) => client,
            Ok(None) => {
                let _ = store::heartbeat(&owner, true, "", "", 0).await;
                tokio::time::sleep(cfg.poll).await;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, "heavy slot failed");
                tokio::time::sleep(cfg.poll).await;
                continue;
            }
        };
        let cycle_started_at = Utc::now().to_rfc3339();
        let started = Instant::now();
        let result = round(&pool, &owner, &cfg, &mut next_port).await;
        drop(heavy);
        let duration = started.elapsed().as_secs();
        match result {
            Ok(()) => {
                let _ = store::heartbeat(&owner, true, "", &cycle_started_at, duration).await;
            }
            Err(err) => {
                tracing::error!(error = %err, "exit round failed");
                let _ = store::heartbeat(&owner, false, &err, &cycle_started_at, duration).await;
            }
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_public_addresses() {
        assert!(public_ip("1.1.1.1").is_some());
        assert!(public_ip("2001:4860:4860::8888").is_some());
        assert!(public_ip("10.0.0.1").is_none());
        assert!(public_ip("127.0.0.1").is_none());
        assert!(public_ip("100.64.1.1").is_none());
        assert!(public_ip("198.18.0.1").is_none());
        assert!(public_ip("240.1.1.1").is_none());
        assert!(public_ip("not-an-ip").is_none());
    }
}
