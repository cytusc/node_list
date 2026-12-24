//! Liveness service: due queue → batched kernels → per-node verdicts.
//!
//! The scheduling and state semantics are those of `internal/liveness`:
//! 3:1 interleaving of available/unavailable nodes, incarnation+digest
//! validation, exponential backoff, one failed round kept as the last positive
//! verdict, and a single owning writer holding the advisory lock.

pub mod store;

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::domain::decode_proxy;
use crate::kernel::{self, Batch, BatchItem, Engine, ProbeStatus, StartError};
use crate::store::{PgPool, PgSettings};
use store::Completed;

pub struct LiveConfig {
    pub workers: usize,
    pub timeout: Duration,
    pub interval: Duration,
    pub poll: Duration,
    pub max_backoff: Duration,
    pub batch_size: usize,
    pub port_base: u16,
}

impl LiveConfig {
    pub fn from_env() -> Self {
        let workers = crate::config::var("LIVENESS_WORKERS")
            .or_else(|| crate::config::var("LIVENESS_XRAY_WORKERS"))
            .or_else(|| crate::config::var("LIVENESS_MIHOMO_WORKERS"))
            .and_then(|v| v.parse().ok())
            .unwrap_or(32usize)
            .clamp(1, 256);
        LiveConfig {
            workers,
            timeout: Duration::from_secs(
                crate::config::var("LIVENESS_TIMEOUT_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(5),
            ),
            interval: Duration::from_secs(
                crate::config::var("LIVENESS_INTERVAL_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(7200),
            ),
            poll: Duration::from_secs(
                crate::config::var("LIVENESS_POLL_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(60),
            ),
            max_backoff: Duration::from_secs(
                crate::config::var("LIVENESS_MAX_BACKOFF_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(86400),
            ),
            batch_size: crate::config::var("LIVENESS_BATCH_SIZE")
                .and_then(|v| v.parse().ok())
                .unwrap_or(300usize)
                .clamp(1, 500),
            port_base: crate::config::var("LIVENESS_PORT_BASE")
                .and_then(|v| v.parse().ok())
                .unwrap_or(21000u16),
        }
    }
}

pub fn backoff(interval: Duration, streak: i64, max: Duration) -> Duration {
    if interval.is_zero() || streak <= 0 {
        return interval;
    }
    let max = if max.is_zero() {
        Duration::from_secs(86400)
    } else {
        max
    };
    let mut delay = interval;
    for _ in 1..streak {
        if delay >= max {
            break;
        }
        delay = delay.saturating_mul(2);
    }
    delay.min(max)
}

pub struct Ports {
    next: AtomicU16,
    base: u16,
    span: u16,
    lock: std::sync::Mutex<()>,
}

impl Ports {
    fn new(base: u16) -> Self {
        Ports {
            next: AtomicU16::new(base),
            base,
            span: 3000,
            lock: std::sync::Mutex::new(()),
        }
    }

    fn reserve(&self, count: usize) -> u16 {
        let _guard = self.lock.lock().expect("ports");
        let mut start = self.next.load(Ordering::Relaxed);
        if start < self.base
            || start.saturating_add(count as u16) > self.base.saturating_add(self.span)
        {
            start = self.base;
        }
        let next = start.saturating_add(count as u16);
        self.next.store(next, Ordering::Relaxed);
        start
    }
}

#[derive(Default, Clone)]
pub struct CheckResult {
    pub checked_at: String,
    pub status: String,
    pub reason: Option<String>,
    pub reachable: bool,
    pub engine: String,
    pub probe_target: Option<String>,
    pub targets: Vec<String>,
    pub latency_ms: u64,
}

impl CheckResult {
    fn valid(&self) -> bool {
        matches!(self.status.as_str(), "reachable" | "unreachable")
    }
}

struct RoundStats {
    counts: std::collections::HashMap<String, i64>,
    in_flight: AtomicUsize,
    queued_xray: usize,
    queued_mihomo: usize,
    last: String,
    started_at: String,
    started: Instant,
    kernel_starts: i64,
    kernel_failures: i64,
    pg_wait_ms: u64,
}

impl RoundStats {
    fn new() -> Self {
        RoundStats {
            counts: Default::default(),
            in_flight: AtomicUsize::new(0),
            queued_xray: 0,
            queued_mihomo: 0,
            last: String::new(),
            started_at: Utc::now().to_rfc3339(),
            started: Instant::now(),
            kernel_starts: 0,
            kernel_failures: 0,
            pg_wait_ms: 0,
        }
    }

    fn record(&mut self, engine: Engine, status: &str) {
        let key = format!("{}:{}", engine.as_str(), status);
        *self.counts.entry(key).or_insert(0) += 1;
    }

    fn payload(&self) -> Value {
        json!({
            "running": true,
            "error": "",
            "xrayQueued": self.queued_xray,
            "mihomoQueued": self.queued_mihomo,
            "inFlight": self.in_flight.load(Ordering::Relaxed),
            "lastCompletedAt": self.last,
            "cycleStartedAt": self.started_at,
            "lastDurationSeconds": self.started.elapsed().as_secs(),
            "peakRssMb": crate::runtime::peak_rss_mb(),
            "kernelStarts": self.kernel_starts,
            "kernelFailures": self.kernel_failures,
            "pgWaitMs": self.pg_wait_ms,
            "counts": self.counts,
        })
    }
}

async fn evaluate(item: &BatchItem, outcome: &kernel::ProbeOutcome, engine: Engine) -> CheckResult {
    let _ = item;
    CheckResult {
        checked_at: Utc::now().to_rfc3339(),
        status: match outcome.status {
            ProbeStatus::Reachable => "reachable".into(),
            ProbeStatus::Unreachable => "unreachable".into(),
            ProbeStatus::ConfigError => "config_error".into(),
            ProbeStatus::Infrastructure => "infrastructure".into(),
        },
        reason: if outcome.status == ProbeStatus::Unreachable {
            Some("target_unreachable".into())
        } else if outcome.error.is_empty() {
            None
        } else {
            Some(outcome.error.clone())
        },
        reachable: outcome.status == ProbeStatus::Reachable,
        engine: engine.as_str().into(),
        probe_target: if outcome.target.is_empty() {
            None
        } else {
            Some(outcome.target.clone())
        },
        targets: kernel::targets(),
        latency_ms: outcome.latency_ms,
    }
}

fn config_error(identity: &str, code: &str) -> CheckResult {
    let _ = identity;
    CheckResult {
        checked_at: Utc::now().to_rfc3339(),
        status: "config_error".into(),
        reason: Some(code.to_string()),
        reachable: false,
        engine: "decode".into(),
        probe_target: None,
        targets: kernel::targets(),
        latency_ms: 0,
    }
}

async fn run_batch(
    pool: &Arc<PgPool>,
    owner: &mut tokio_postgres::Client,
    cfg: &LiveConfig,
    ports: &Ports,
    stats: &mut RoundStats,
    items: Vec<BatchItem>,
    digest: &std::collections::HashMap<String, (String, String)>,
    engine_hint: Option<Engine>,
) {
    if items.is_empty() {
        return;
    }
    // A batch can take most of a minute at 2C2G concurrency. Refresh the
    // heartbeat at every chunk so the container health check does not go stale
    // in the middle of a long round.
    let _ = store::heartbeat(owner, stats.payload()).await;
    let base = ports.reserve(items.len());
    let engine = engine_hint.unwrap_or_else(|| {
        if items.iter().all(|item| kernel::xray_supported(&item.proxy)) {
            Engine::Xray
        } else {
            Engine::Mihomo
        }
    });
    match Batch::start(items.clone(), base, Some(engine)).await {
        Ok(mut batch) => {
            stats.kernel_starts += 1;
            let engine = batch.engine;
            let semaphore = Arc::new(Semaphore::new(cfg.workers));
            let mut handles = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                let Some(url) = batch.proxy_url(index) else {
                    continue;
                };
                let permit = match semaphore.clone().acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => break,
                };
                stats.in_flight.fetch_add(1, Ordering::Relaxed);
                let timeout = cfg.timeout;
                let identity = item.identity.clone();
                handles.push(tokio::spawn(async move {
                    let outcome = kernel::probe(&url, timeout).await;
                    drop(permit);
                    (identity, outcome)
                }));
            }
            let mut completed = Vec::with_capacity(handles.len());
            for handle in handles {
                let Ok((identity, outcome)) = handle.await else {
                    continue;
                };
                stats.in_flight.fetch_sub(1, Ordering::Relaxed);
                let Some((incarnation, node_digest)) = digest.get(&identity) else {
                    continue;
                };
                let Some(item) = items.iter().find(|item| item.identity == identity) else {
                    continue;
                };
                let result = evaluate(item, &outcome, engine).await;
                stats.record(engine, &result.status);
                completed.push(Completed {
                    identity,
                    incarnation: incarnation.clone(),
                    digest: node_digest.clone(),
                    result,
                });
            }
            if let Err(err) = store::save_batch(
                owner,
                &completed,
                cfg.interval,
                cfg.max_backoff,
            )
            .await
            {
                tracing::warn!(error = %err, count = completed.len(), "liveness batch save failed");
            }
            batch.kill();
        }
        Err(StartError::Config(message)) => {
            stats.kernel_failures += 1;
            if items.len() == 1 {
                let item = &items[0];
                let result = config_error(&item.identity, "kernel_rejected");
                tracing::warn!(identity = item.identity, error = %message, "node config rejected");
                if let Some((incarnation, digest)) = digest.get(&item.identity) {
                    let completed = [Completed {
                        identity: item.identity.clone(),
                        incarnation: incarnation.clone(),
                        digest: digest.clone(),
                        result,
                    }];
                    if let Err(err) =
                        store::save_batch(owner, &completed, cfg.interval, cfg.max_backoff).await
                    {
                        tracing::warn!(error = %err, identity = item.identity, "liveness save failed");
                    }
                }
                stats.record(engine, "config_error");
            } else {
                // Bisect: one bad config must not take its batch down.
                let mid = items.len() / 2;
                let (left, right) = items.split_at(mid);
                let left = left.to_vec();
                let right = right.to_vec();
                Box::pin(run_batch(
                    pool,
                    &mut *owner,
                    cfg,
                    ports,
                    stats,
                    left,
                    digest,
                    Some(engine),
                ))
                .await;
                Box::pin(run_batch(
                    pool,
                    &mut *owner,
                    cfg,
                    ports,
                    stats,
                    right,
                    digest,
                    Some(engine),
                ))
                .await;
            }
        }
        Err(StartError::Spawn(message)) => {
            stats.kernel_failures += 1;
            tracing::warn!(error = %message, "kernel unavailable");
            let mut completed = Vec::with_capacity(items.len());
            for item in &items {
                let mut result = config_error(&item.identity, "kernel_unavailable");
                result.status = "infrastructure".into();
                result.engine = engine.as_str().into();
                if let Some((incarnation, digest)) = digest.get(&item.identity) {
                    completed.push(Completed {
                        identity: item.identity.clone(),
                        incarnation: incarnation.clone(),
                        digest: digest.clone(),
                        result,
                    });
                }
                stats.record(engine, "infrastructure");
            }
            if let Err(err) =
                store::save_batch(owner, &completed, cfg.interval, cfg.max_backoff).await
            {
                tracing::warn!(error = %err, count = completed.len(), "liveness batch save failed");
            }
        }
    }
}

struct Cycle {
    started: Instant,
    started_at: String,
    target: i64,
    processed: i64,
}

impl RoundStats {
    fn from_cycle(cycle: &Cycle) -> Self {
        RoundStats {
            started_at: cycle.started_at.clone(),
            started: cycle.started,
            ..RoundStats::new()
        }
    }
}

async fn round(
    pool: &Arc<PgPool>,
    owner: &mut tokio_postgres::Client,
    cfg: &LiveConfig,
    ports: &Ports,
    cycle: &mut Option<Cycle>,
) -> Result<(), String> {
    let due = store::due(pool, (cfg.batch_size * cfg.workers).clamp(64, 8192)).await?;
    if due.is_empty() {
        if let Some(cycle) = cycle.take() {
            let mut stats = RoundStats::from_cycle(&cycle);
            stats.last = Utc::now().to_rfc3339();
            store::heartbeat(owner, stats.payload()).await?;
        } else {
            // An idle worker still needs a fresh heartbeat for `-health`.
            store::heartbeat_owner(owner, true, "").await?;
        }
        return Ok(());
    }
    if cycle.is_none() {
        let target = store::due_count(pool).await?.max(due.len() as i64);
        *cycle = Some(Cycle {
            started: Instant::now(),
            started_at: Utc::now().to_rfc3339(),
            target,
            processed: 0,
        });
    }
    let mut stats = RoundStats::from_cycle(cycle.as_ref().expect("cycle"));
    stats.pg_wait_ms = pool.wait_ms();
    let mut handled = 0i64;
    let mut digests: std::collections::HashMap<String, (String, String)> = Default::default();
    let mut xray_items: Vec<BatchItem> = Vec::new();
    let mut mihomo_items: Vec<BatchItem> = Vec::new();
    let mut decode_failures: Vec<Completed> = Vec::new();

    for candidate in &due {
        digests.insert(
            candidate.identity.clone(),
            (candidate.incarnation.clone(), candidate.digest.clone()),
        );
        match decode_proxy(&candidate.node) {
            Ok(proxy) => {
                let item = BatchItem {
                    identity: candidate.identity.clone(),
                    proxy,
                };
                if kernel::xray_supported(&item.proxy) {
                    xray_items.push(item);
                } else {
                    mihomo_items.push(item);
                }
            }
            Err(err) => {
                let result = config_error(&candidate.identity, &err.code());
                stats.record(Engine::Xray, "config_error");
                decode_failures.push(Completed {
                    identity: candidate.identity.clone(),
                    incarnation: candidate.incarnation.clone(),
                    digest: candidate.digest.clone(),
                    result,
                });
                handled += 1;
            }
        }
    }
    if !decode_failures.is_empty() {
        store::save_batch(owner, &decode_failures, cfg.interval, cfg.max_backoff).await?;
    }

    // Keep batches bounded; the scheduler will pick up the rest next poll.
    let xray_chunks: Vec<Vec<BatchItem>> = if xray_items.len() > cfg.batch_size {
        xray_items
            .chunks(cfg.batch_size)
            .map(|c| c.to_vec())
            .collect()
    } else if xray_items.is_empty() {
        Vec::new()
    } else {
        vec![xray_items]
    };
    let mihomo_chunks: Vec<Vec<BatchItem>> = if mihomo_items.len() > cfg.batch_size {
        mihomo_items
            .chunks(cfg.batch_size)
            .map(|c| c.to_vec())
            .collect()
    } else if mihomo_items.is_empty() {
        Vec::new()
    } else {
        vec![mihomo_items]
    };
    stats.queued_xray = xray_chunks.len();
    stats.queued_mihomo = mihomo_chunks.len();

    // A round can cover thousands of due nodes, so the memory slot is taken
    // per batch, not for the whole round. If another service owns it, the
    // remaining chunks stay due and the next poll picks them up.
    'batches: {
        for chunk in xray_chunks {
            let Some(heavy) = pool.acquire_heavy("node-liveness-heavy").await? else {
                break 'batches;
            };
            handled += chunk.len() as i64;
            run_batch(
                pool,
                &mut *owner,
                cfg,
                ports,
                &mut stats,
                chunk,
                &digests,
                Some(Engine::Xray),
            )
            .await;
            drop(heavy);
        }
        for chunk in mihomo_chunks {
            let Some(heavy) = pool.acquire_heavy("node-liveness-heavy").await? else {
                break 'batches;
            };
            handled += chunk.len() as i64;
            run_batch(
                pool,
                &mut *owner,
                cfg,
                ports,
                &mut stats,
                chunk,
                &digests,
                Some(Engine::Mihomo),
            )
            .await;
            drop(heavy);
        }
    }

    if let Some(cycle) = cycle.as_mut() {
        cycle.processed += handled;
    }
    stats.last = Utc::now().to_rfc3339();
    store::heartbeat(owner, stats.payload()).await?;
    if cycle
        .as_ref()
        .is_some_and(|cycle| cycle.processed >= cycle.target)
    {
        *cycle = None;
    }
    Ok(())
}

pub async fn run() -> Result<(), String> {
    let cfg = LiveConfig::from_env();
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    crate::store::ensure_schema(&pool).await?;
    let mut owner = store::acquire(&pool).await?;
    let ports = Ports::new(cfg.port_base);
    tracing::info!(
        workers = cfg.workers,
        batch = cfg.batch_size,
        "node-liveness started"
    );
    let mut last_error = String::new();
    let mut cycle: Option<Cycle> = None;
    loop {
        match round(&pool, &mut owner, &cfg, &ports, &mut cycle).await {
            Ok(()) => last_error.clear(),
            Err(err) => {
                if err != last_error {
                    tracing::error!(error = %err, "liveness round failed");
                    last_error = err;
                }
                let _ = store::heartbeat_owner(&owner, false, &last_error).await;
            }
        }
        tokio::time::sleep(cfg.poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(
            backoff(Duration::from_secs(60), 0, Duration::from_secs(3600)),
            Duration::from_secs(60)
        );
        assert_eq!(
            backoff(Duration::from_secs(60), 1, Duration::from_secs(3600)),
            Duration::from_secs(60)
        );
        assert_eq!(
            backoff(Duration::from_secs(60), 3, Duration::from_secs(3600)),
            Duration::from_secs(240)
        );
        assert_eq!(
            backoff(Duration::from_secs(1800), 20, Duration::from_secs(3600)),
            Duration::from_secs(3600)
        );
    }

    #[test]
    fn config_errors_are_not_valid_verdicts() {
        let result = config_error("n1", "invalid_endpoint");
        assert!(!result.valid());
        assert_eq!(result.status, "config_error");
    }

    #[test]
    fn ports_wrap_and_never_overlap() {
        let ports = Ports::new(21000);
        assert_eq!(ports.reserve(2), 21000);
        assert_eq!(ports.reserve(2), 21002);
    }
}
