//! One bounded probe pipeline updates liveness and the current exit mapping.
pub mod store;

use std::sync::Arc;
use std::sync::atomic::{AtomicU16, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use crate::domain::decode_proxy;
use crate::kernel::{self, Batch, BatchItem, Engine, ProbeStatus, StartError};
use crate::store::{PgPool, PgSettings};

pub struct LiveConfig {
    pub workers: usize,
    pub timeout: Duration,
    pub interval: Duration,
    pub retry: Duration,
    pub exit_interval: Duration,
    pub exit_retry: Duration,
    pub exit_timeout: Duration,
    pub endpoints: Vec<String>,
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
            retry: Duration::from_secs(
                crate::config::env_num("LIVENESS_RETRY_SECONDS", 60, 1, 86400).unwrap_or(60) as u64,
            ),
            exit_interval: Duration::from_secs(
                crate::config::env_num("EXIT_INTERVAL_SECONDS", 14400, 1, 19800).unwrap_or(14400)
                    as u64,
            ),
            exit_retry: Duration::from_secs(
                crate::config::env_num("EXIT_RETRY_SECONDS", 300, 1, 1800).unwrap_or(300) as u64,
            ),
            exit_timeout: Duration::from_secs(
                crate::config::env_num("EXIT_TIMEOUT_SECONDS", 15, 1, 60).unwrap_or(15) as u64,
            ),
            endpoints: crate::exitprobe::endpoints_from_env(),
            poll: Duration::from_secs(
                crate::config::var("LIVENESS_POLL_SECONDS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(5u64)
                    .clamp(1, 15),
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
    in_flight: Arc<AtomicUsize>,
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
            in_flight: Arc::new(AtomicUsize::new(0)),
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

fn evaluate(outcome: &kernel::ProbeOutcome, engine: Engine) -> CheckResult {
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

type ProbeItem = (store::Candidate, BatchItem);

/// A kernel runs at most one bounded chunk. If only one malformed config
/// prevents start, bisect to avoid punishing unrelated candidates.
async fn attempt(
    owner: &tokio_postgres::Client,
    cfg: &LiveConfig,
    ports: &Ports,
    stats: &mut RoundStats,
    items: Vec<ProbeItem>,
    engine: Engine,
) -> Vec<store::Completed> {
    if items.is_empty() {
        return Vec::new();
    }
    let _ = store::heartbeat(owner, stats.payload()).await;
    let base = ports.reserve(items.len());
    match Batch::start(
        items.iter().map(|(_, item)| item.clone()).collect(),
        base,
        Some(engine),
    )
    .await
    {
        Ok(mut batch) => {
            stats.kernel_starts += 1;
            let engine = batch.engine;
            let work = items
                .into_iter()
                .enumerate()
                .filter_map(|(index, (candidate, _))| {
                    batch.proxy_url(index).map(|url| (candidate, url))
                })
                .collect::<Vec<_>>();
            let mut results = Vec::with_capacity(work.len());
            let in_flight = Arc::clone(&stats.in_flight);
            let mut pending = stream::iter(work)
                .map(|(candidate, url)| {
                    let in_flight = Arc::clone(&in_flight);
                    async move {
                        in_flight.fetch_add(1, Ordering::Relaxed);
                        let liveness = evaluate(&kernel::probe(&url, cfg.timeout).await, engine);
                        let exit = if liveness.reachable && candidate.echo_due {
                            Some(
                                crate::exitprobe::probe_one(&url, &cfg.endpoints, cfg.exit_timeout)
                                    .await,
                            )
                        } else {
                            None
                        };
                        in_flight.fetch_sub(1, Ordering::Relaxed);
                        store::Completed {
                            candidate,
                            liveness,
                            exit,
                        }
                    }
                })
                .buffer_unordered(cfg.workers);
            let mut beats = tokio::time::interval(Duration::from_secs(15));
            beats.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _=beats.tick() => { let _=store::heartbeat(owner,stats.payload()).await; },
                    result=pending.next() => match result {
                        Some(done) => results.push(done),
                        None => break,
                    }
                }
            }
            batch.kill();
            results
        }
        Err(StartError::Config(_)) if items.len() > 1 => {
            stats.kernel_failures += 1;
            let mut left = items;
            let right = left.split_off(left.len() / 2);
            let mut results = Box::pin(attempt(owner, cfg, ports, stats, left, engine)).await;
            results.extend(Box::pin(attempt(owner, cfg, ports, stats, right, engine)).await);
            results
        }
        Err(error) => {
            stats.kernel_failures += 1;
            let (reason, status) = match error {
                StartError::Config(_) => ("kernel_rejected", "config_error"),
                StartError::Spawn(_) => ("kernel_unavailable", "infrastructure"),
            };
            items
                .into_iter()
                .map(|(candidate, _)| {
                    let mut liveness = config_error(&candidate.identity, reason);
                    liveness.status = status.into();
                    liveness.engine = engine.as_str().into();
                    store::Completed {
                        candidate,
                        liveness,
                        exit: None,
                    }
                })
                .collect()
        }
    }
}

async fn round(
    pool: &Arc<PgPool>,
    owner: &mut tokio_postgres::Client,
    cfg: &LiveConfig,
    ports: &Ports,
) -> Result<bool, String> {
    let due = store::due(pool, cfg.batch_size).await?;
    if due.is_empty() {
        return Ok(false);
    }
    let mut stats = RoundStats::new();
    let mut invalid = Vec::new();
    let mut xray = Vec::new();
    let mut mihomo = Vec::new();
    let mut xray_inputs = std::collections::HashMap::new();
    for candidate in due {
        match decode_proxy(&candidate.node) {
            Ok(proxy) => {
                let item = BatchItem {
                    identity: candidate.identity.clone(),
                    proxy,
                };
                if kernel::xray_supported(&item.proxy) {
                    xray_inputs.insert(candidate.identity.clone(), item.clone());
                    xray.push((candidate, item));
                } else {
                    mihomo.push((candidate, item));
                }
            }
            Err(err) => {
                let liveness = config_error(&candidate.identity, &err.code());
                invalid.push(store::Completed {
                    candidate,
                    liveness,
                    exit: None,
                });
            }
        }
    }
    stats.queued_xray = xray.len();
    stats.queued_mihomo = mihomo.len();
    stats.pg_wait_ms = pool.wait_ms();
    // Conversion and probing use the same resource slot; no two kernels are
    // resident even when an Xray group falls back to Mihomo.
    let Some(_heavy) = pool.acquire_heavy("probe-batch").await? else {
        return Ok(false);
    };
    let mut results = invalid;
    for done in attempt(owner, cfg, ports, &mut stats, xray, Engine::Xray).await {
        if done.liveness.reachable {
            results.push(done);
        } else if let Some(item) = xray_inputs.remove(&done.candidate.identity) {
            mihomo.push((done.candidate, item));
        }
    }
    results.extend(attempt(owner, cfg, ports, &mut stats, mihomo, Engine::Mihomo).await);
    // The IO-bound kernel work is finished; release the shared slot before DB writes.
    drop(_heavy);
    for done in &results {
        let engine = if done.liveness.engine == "xray" {
            Engine::Xray
        } else {
            Engine::Mihomo
        };
        stats.record(engine, &done.liveness.status);
    }
    store::save_batch(owner, &results, cfg).await?;
    stats.last = Utc::now().to_rfc3339();
    store::heartbeat(owner, stats.payload()).await?;
    Ok(true)
}

pub async fn run() -> Result<(), String> {
    let cfg = LiveConfig::from_env();
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    crate::store::ensure_schema(&pool).await?;
    let mut owner = store::acquire(&pool).await?;
    let ports = Ports::new(cfg.port_base);
    // Explicitly reject an old independent exit writer during transition.
    let owns_exit: bool=owner.query_one(
       "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-explorer-service:exit-provision'))",&[]
    ).await.map_err(|err| format!("exit ownership: {err}"))?.get(0);
    if !owns_exit {
        return Err("stop the old exit-provision writer before starting the combined probe".into());
    }
    let mut last_beat = Instant::now() - Duration::from_secs(15);
    loop {
        match round(&pool, &mut owner, &cfg, &ports).await {
            Ok(true) => last_beat = Instant::now(),
            Ok(false) if last_beat.elapsed() >= Duration::from_secs(15) => {
                store::heartbeat_owner(&owner, true, "").await?;
                last_beat = Instant::now();
            }
            Ok(false) => {}
            Err(err) => {
                store::heartbeat_owner(&owner, false, &err).await?;
                tracing::error!(error=%err,"probe batch failed");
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
