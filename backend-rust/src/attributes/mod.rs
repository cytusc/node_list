//! Exit-IP enrichment: classification vote, IPPure risk and country fallback.
//!
//! Enrichment never probes nodes and never touches availability. It requires a
//! current verified exit observation for the same incarnation.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, Semaphore};

use crate::collector::ipfinal::{IpFinalClient, IpFinalDetail, IpFinalResult};
use crate::collector::{IppureClient, IppureResult};
use crate::ipcheck::{self, Evidence};
use crate::kernel::{self, Batch, BatchItem, Engine};
use crate::store::{PgPool, PgSettings};

const ELIGIBLE: &str = r#"n.available AND e.ip<>'' AND e.payload->>'verified'='true' AND coalesce(e.payload->>'error','')=''
 AND e.payload->>'incarnation'=n.incarnation AND e.payload->>'ip'=e.ip
 AND pg_input_is_valid(e.ip,'inet') AND e.ip !~ '/' AND e.ip !~ '%'
 AND e.ip=host(CASE WHEN pg_input_is_valid(e.ip,'inet') THEN e.ip::inet END)
 AND NOT (CASE WHEN pg_input_is_valid(e.ip,'inet') THEN e.ip::inet END <<= ANY(ARRAY[
 '0.0.0.0/8','10.0.0.0/8','100.64.0.0/10','127.0.0.0/8','169.254.0.0/16','172.16.0.0/12','192.168.0.0/16','192.0.0.0/24','192.0.2.0/24','198.18.0.0/15','198.51.100.0/24','203.0.113.0/24','224.0.0.0/3','::/128','::1/128','::ffff:0:0/96','fc00::/7','fe80::/10','ff00::/8','2001:db8::/32']::inet[]))"#;

const HAS_CLASS: &str = r#"(jsonb_typeof(a.payload->'classification'->'types')='array' AND a.payload->'classification'->'types'<>'[]'::jsonb
 OR coalesce(a.payload->'attributes','[]'::jsonb) ?| ARRAY['住宅IP','商业宽带','机房IP','移动网络','教育IP','政府IP','银行网络','组织网络','军事网络','图书馆网络','CDN','搜索引擎','保留IP','其他网络'])"#;

fn filters() -> String {
    format!(
        "(NOT coalesce({HAS_CLASS},false) OR (position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success') OR coalesce(a.payload->>'country','')='')"
    )
}

fn risk_only() -> String {
    format!(
        "((position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success') AND coalesce({HAS_CLASS},false) AND coalesce(a.payload->>'country','')<>'')"
    )
}

/// IPv4 IPs without a recorded risk-provider attempt. Legacy rows that only
/// have a country/classification placeholder must stay eligible even when an
/// old retry timestamp was written without ever calling a risk provider.
fn risk_unattempted() -> String {
    "(position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success' AND coalesce(a.payload->>'riskQueryAttemptAt','')='' AND coalesce(a.payload->>'ipfinalQueryAttemptAt','')='')"
        .to_string()
}

fn due_sql(allow_risk_waiting: bool) -> String {
    let risk_gate = if allow_risk_waiting {
        String::new()
    } else {
        format!(" AND NOT {}", risk_only())
    };
    let unattempted = risk_unattempted();
    format!(
        "SELECT e.ip,coalesce(a.payload,'{{}}'::jsonb),(NOT coalesce({HAS_CLASS},false)),(position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success'),(coalesce(a.payload->>'country','')='') FROM (SELECT DISTINCT e.ip FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) WHERE {ELIGIBLE}) e LEFT JOIN node_explorer_ip_attributes a ON a.ip=e.ip AND coalesce(a.payload->>'ip',a.ip)=e.ip LEFT JOIN node_explorer_attribute_attempts t ON t.ip=e.ip WHERE (NOT coalesce({HAS_CLASS},false) OR (position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success') OR coalesce(a.payload->>'country','')=''){risk_gate} AND (t.ip IS NULL OR t.next_at<=now() OR {unattempted}) ORDER BY CASE WHEN {unattempted} THEN 0 ELSE 1 END,coalesce(t.next_at,'1970-01-01'::timestamptz),e.ip LIMIT $1"
    )
}

#[derive(Clone)]
pub struct Candidate {
    pub ip: String,
    pub previous: Value,
    pub classification_missing: bool,
    pub risk_missing: bool,
    pub country_missing: bool,
}

pub struct Config {
    pub workers: usize,
    pub timeout: Duration,
    pub retry: Duration,
    pub poll: Duration,
    pub carrier_policy: CarrierPolicy,
    pub ipfinal_policy: CarrierPolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RiskProvider {
    Ippure,
    IpFinal,
}

impl RiskProvider {
    fn key(self) -> &'static str {
        match self {
            RiskProvider::Ippure => "ippure",
            RiskProvider::IpFinal => "ipfinal",
        }
    }

    fn label(self) -> &'static str {
        match self {
            RiskProvider::Ippure => "IPPure",
            RiskProvider::IpFinal => "IPFinal",
        }
    }

    fn carrier_table(self) -> &'static str {
        match self {
            RiskProvider::Ippure => "node_explorer_ippure_carriers",
            RiskProvider::IpFinal => "node_explorer_ipfinal_carriers",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CarrierPolicy {
    pub exit_fail_cooldown: Duration,
    pub exit_quota_cooldown: Duration,
    pub exit_block_cooldown: Duration,
    pub allow_direct: bool,
}

fn env_seconds(name: &str, default: u64) -> Duration {
    Duration::from_secs(
        crate::config::var(name)
            .and_then(|raw| raw.trim().parse().ok())
            .unwrap_or(default),
    )
}

impl CarrierPolicy {
    pub fn from_env() -> Self {
        Self::from_env_prefix("IPPURE")
    }

    pub fn from_env_prefix(prefix: &str) -> Self {
        CarrierPolicy {
            exit_fail_cooldown: env_seconds(&format!("{prefix}_EXIT_FAIL_COOLDOWN_SECONDS"), 1800),
            exit_quota_cooldown: env_seconds(
                &format!("{prefix}_EXIT_QUOTA_COOLDOWN_SECONDS"),
                21600,
            ),
            exit_block_cooldown: env_seconds(&format!("{prefix}_EXIT_HTTP_COOLDOWN_SECONDS"), 1800),
            allow_direct: crate::config::env_flag(&format!("{prefix}_DIRECT_FALLBACK"), false),
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        Config {
            workers: crate::config::var("ATTRIBUTES_WORKERS")
                .or_else(|| crate::config::var("ATTR_WORKERS"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(4usize)
                .clamp(1, 32),
            timeout: Duration::from_secs(
                crate::config::var("ATTRIBUTES_TIMEOUT_SECONDS")
                    .or_else(|| crate::config::var("ATTR_TIMEOUT_SECONDS"))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(30),
            ),
            retry: Duration::from_secs(
                crate::config::var("ATTRIBUTES_RETRY_SECONDS")
                    .or_else(|| crate::config::var("ATTR_RETRY_SECONDS"))
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(21600),
            ),
            poll: Duration::from_secs(1),
            carrier_policy: CarrierPolicy::from_env(),
            ipfinal_policy: CarrierPolicy::from_env_prefix("IPFINAL"),
        }
    }
}

pub async fn acquire(pool: &Arc<PgPool>) -> Result<tokio_postgres::Client, String> {
    let client = pool.settings().dedicated("node-attributes").await?;
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-explorer-service:exit-attributes'))",
            &[],
        )
        .await
        .map_err(|err| format!("advisory lock: {err}"))?
        .get(0);
    if !locked {
        return Err("exit-attributes already running".into());
    }
    Ok(client)
}

async fn due(
    client: &tokio_postgres::Client,
    limit: i64,
    allow_risk_waiting: bool,
) -> Result<Vec<Candidate>, String> {
    let rows = client
        .query(&due_sql(allow_risk_waiting), &[&limit])
        .await
        .map_err(|err| format!("attributes due: {err}"))?;
    Ok(rows
        .into_iter()
        .map(|row| Candidate {
            ip: row.get(0),
            previous: row.get(1),
            classification_missing: row.get(2),
            risk_missing: row.get(3),
            country_missing: row.get(4),
        })
        .collect())
}

async fn current(client: &tokio_postgres::Client, ip: &str) -> Result<bool, String> {
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) LEFT JOIN node_explorer_ip_attributes a ON a.ip=e.ip AND coalesce(a.payload->>'ip',a.ip)=e.ip WHERE e.ip=$1 AND {ELIGIBLE} AND ({}) )",
        filters()
    );
    let exists: bool = client
        .query_one(&sql, &[&ip])
        .await
        .map_err(|err| format!("attributes current: {err}"))?
        .get(0);
    Ok(exists)
}

async fn risk_providers_ready(client: &tokio_postgres::Client) -> Result<(bool, bool), String> {
    let deadline = Utc::now() + chrono::Duration::seconds(10);
    let row = client
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM node_explorer_attribute_limits
                                WHERE provider='ippure' AND next_at > $1),
                    NOT EXISTS (SELECT 1 FROM node_explorer_attribute_limits
                                WHERE provider='ipfinal' AND next_at > $1)",
            &[&deadline],
        )
        .await
        .map_err(|err| format!("provider limit: {err}"))?;
    Ok((row.get(0), row.get(1)))
}

async fn before_provider(client: &tokio_postgres::Client, provider: &str) -> Result<(), String> {
    let next: Option<DateTime<Utc>> = client
        .query_opt(
            "SELECT next_at FROM node_explorer_attribute_limits WHERE provider=$1",
            &[&provider],
        )
        .await
        .map_err(|err| format!("provider limit: {err}"))?
        .map(|row| row.get(0));
    let Some(next) = next else {
        return Ok(());
    };
    let wait = next - Utc::now();
    if wait > chrono::Duration::seconds(10) {
        return Err("provider cooling down".into());
    }
    if wait > chrono::Duration::zero() {
        tokio::time::sleep(wait.to_std().unwrap_or_default()).await;
    }
    Ok(())
}

async fn after_provider(
    client: &tokio_postgres::Client,
    provider: &str,
    next: DateTime<Utc>,
) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO node_explorer_attribute_limits VALUES($1,$2) ON CONFLICT(provider) DO UPDATE SET next_at=greatest(node_explorer_attribute_limits.next_at,EXCLUDED.next_at)",
            &[&provider, &next],
        )
        .await
        .map_err(|err| format!("provider limit write: {err}"))?;
    Ok(())
}

fn carrier_port_base() -> u16 {
    crate::config::var("ATTRIBUTES_CARRIER_PORT_BASE")
        .and_then(|value| value.parse().ok())
        .unwrap_or(24000)
}

fn is_transport_code(code: &str) -> bool {
    matches!(
        code,
        "TIMEOUT" | "TLS_ERROR" | "DNS_ERROR" | "CONNECTION_RESET" | "NETWORK_ERROR"
    )
}

/// Which layer a failed IPPure query belongs to. Only provider-wide failures
/// may cool down IPPure globally; carrier failures cool down the carrier exit
/// and target failures only consume that target's retry budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErrorScope {
    Carrier,
    Target,
    Provider,
}

fn risk_error_scope(code: &str) -> ErrorScope {
    if is_transport_code(code) || code == "carrier-failed" {
        return ErrorScope::Carrier;
    }
    match code {
        "upstream-quota" | "http-403" | "http-429" | "upstream-refused" | "signature-failed"
        | "invalid-json" | "pow-failed" | "decrypt-failed" => ErrorScope::Carrier,
        "incomplete-data" | "ip-mismatch" | "invalid-percentage" | "request-failed"
        | "unsupported-ipv6" => ErrorScope::Target,
        _ => ErrorScope::Provider,
    }
}

/// Carrier-dependent rejections that still indicate upstream blocking when
/// every sampled exit hits them.
fn is_block_code(code: &str) -> bool {
    matches!(
        code,
        "http-403"
            | "http-429"
            | "upstream-refused"
            | "signature-failed"
            | "invalid-json"
            | "pow-failed"
            | "decrypt-failed"
    )
}

/// Only when every attempted carrier was rejected with a blocking code does
/// the failure point at IPPure itself; mixed transport or quota errors stay
/// carrier-level.
fn all_carriers_blocked(codes: &[String]) -> bool {
    !codes.is_empty() && codes.iter().all(|code| is_block_code(code))
}

fn carrier_cooldown(policy: &CarrierPolicy, code: &str, retry_after: Option<Duration>) -> Duration {
    match code {
        "upstream-quota" => policy.exit_quota_cooldown,
        // A server-provided Retry-After is a lower bound; never shorten it to
        // the default block cooldown.
        "http-429" => retry_after
            .unwrap_or(policy.exit_block_cooldown)
            .max(Duration::from_secs(1)),
        "http-403" | "upstream-refused" | "signature-failed" | "invalid-json" | "pow-failed"
        | "decrypt-failed" => policy.exit_block_cooldown,
        _ => policy.exit_fail_cooldown,
    }
}

/// Adds an untrusted cooldown to `now` without panicking when the value falls
/// outside chrono's representable date range; such a wait saturates to the
/// maximum date instead of retrying early.
fn retry_deadline(now: DateTime<Utc>, cooldown: Duration) -> DateTime<Utc> {
    chrono::Duration::from_std(cooldown)
        .ok()
        .and_then(|delta| now.checked_add_signed(delta))
        .unwrap_or(DateTime::<Utc>::MAX_UTC)
}

/// Least-recently-used exit IPs come first; `random()` picks the node for an
/// exit IP shared by several nodes and breaks ties between unused exit IPs.
/// Each risk provider keeps its own carrier cooldown table.
fn carrier_sql(provider: RiskProvider) -> String {
    format!(
        "SELECT c.ip,c.identity,c.node FROM (SELECT DISTINCT ON (e.ip) e.ip AS ip,n.identity,n.node,coalesce(s.last_used_at,'epoch'::timestamptz) AS last_used_at FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) LEFT JOIN {} s ON s.ip=e.ip WHERE {ELIGIBLE} AND e.ip<>$2 AND (s.next_at IS NULL OR s.next_at<=now()) ORDER BY e.ip,random()) c ORDER BY c.last_used_at ASC,random() LIMIT $1",
        provider.carrier_table()
    )
}

async fn carrier_items(
    client: &tokio_postgres::Client,
    provider: RiskProvider,
    limit: i64,
    target: &str,
) -> Result<Vec<(String, BatchItem)>, String> {
    let rows = client
        .query(&carrier_sql(provider), &[&limit, &target])
        .await
        .map_err(|err| format!("attributes carriers: {err}"))?;
    let mut items = Vec::new();
    for row in rows {
        let exit_ip: String = row.get(0);
        let identity: String = row.get(1);
        let node: Value = row.get(2);
        if let Ok(proxy) = crate::domain::decode_proxy(&node) {
            items.push((exit_ip, BatchItem { identity, proxy }));
            if items.len() >= 3 {
                break;
            }
        }
    }
    Ok(items)
}

#[derive(Clone)]
struct Lookup {
    evidence: Vec<Evidence>,
    risk: Option<IppureResult>,
    risk_error: String,
    risk_attempted: bool,
    query_mode: String,
    ipfinal: Option<IpFinalResult>,
    ipfinal_error: String,
    ipfinal_attempted: bool,
    country: String,
}

fn has_data(lookup: &Lookup, ip: &str) -> bool {
    if lookup.risk.as_ref().is_some_and(|risk| risk.ip == ip) {
        return true;
    }
    if lookup
        .ipfinal
        .as_ref()
        .is_some_and(|result| result.risk.ip == ip)
    {
        return true;
    }
    if lookup.country.len() == 2 && lookup.country.chars().all(|c| c.is_ascii_uppercase()) {
        return true;
    }
    lookup.evidence.iter().any(|e| {
        e.ip == ip
            && e.query_status == "success"
            && (!e.asn.is_empty()
                || !e.asn_type.is_empty()
                || !e.usage_type.is_empty()
                || !e.company_type.is_empty()
                || e.hosting.is_some())
    })
}

/// Risk is still missing because no risk provider was contacted for this IP
/// (global cooldown, no carrier available, or a carrier-side failure).
fn risk_deferred(candidate: &Candidate, lookup: &Lookup) -> bool {
    candidate.risk_missing
        && lookup.risk.is_none()
        && lookup.ipfinal.is_none()
        && !lookup.risk_attempted
        && !lookup.ipfinal_attempted
}

/// A risk provider was reached for this IP and rejected the target data.
fn risk_failed(candidate: &Candidate, lookup: &Lookup) -> bool {
    candidate.risk_missing
        && lookup.risk.is_none()
        && lookup.ipfinal.is_none()
        && (lookup.risk_attempted || lookup.ipfinal_attempted)
}

enum RiskOutcome {
    Success {
        risk: IppureResult,
        detail: Option<IpFinalDetail>,
        mode: &'static str,
    },
    /// The provider answered about this target IP but the data is unusable.
    TargetFailed(String),
    /// No carrier could reach the provider; the target keeps its retry slot.
    CarrierUnavailable(String),
    /// The provider itself is unhealthy or rate-limiting globally.
    ProviderFailed(String),
}

enum RiskAttempt {
    Success {
        risk: IppureResult,
        detail: Option<IpFinalDetail>,
        mode: String,
    },
    TargetFailed(String),
    /// Not attempted for this target (cooldown, no carrier, provider failure).
    Deferred {
        code: String,
    },
}

struct RiskSlot {
    provider: RiskProvider,
    policy: CarrierPolicy,
    lock: Mutex<()>,
    next: Mutex<Instant>,
}

struct Enricher {
    classification: ipcheck::Client,
    risk: Arc<IppureClient>,
    ipfinal: Arc<IpFinalClient>,
    client: tokio_postgres::Client,
    ippure_slot: RiskSlot,
    ipfinal_slot: RiskSlot,
    geo_lock: Mutex<()>,
    geo_next: Mutex<Instant>,
}

impl Enricher {
    async fn mark_carrier_success(&self, provider: RiskProvider, exit_ip: &str) {
        if exit_ip.is_empty() {
            return;
        }
        let table = provider.carrier_table();
        let sql = format!(
            "INSERT INTO {table}(ip,last_used_at,failures,last_error,updated_at) VALUES($1,now(),0,'',now()) ON CONFLICT(ip) DO UPDATE SET last_used_at=now(),next_at=NULL,failures=0,last_error='',updated_at=now()"
        );
        if let Err(err) = self.client.execute(&sql, &[&exit_ip]).await {
            tracing::warn!(error = %err, provider = provider.label(), carrier_exit_ip = exit_ip, "risk carrier state write failed");
        }
    }

    async fn mark_carrier_failure(
        &self,
        provider: RiskProvider,
        policy: &CarrierPolicy,
        exit_ip: &str,
        code: &str,
        retry_after: Option<Duration>,
    ) {
        if exit_ip.is_empty() {
            return;
        }
        let cooldown = carrier_cooldown(policy, code, retry_after);
        let next = retry_deadline(Utc::now(), cooldown);
        let table = provider.carrier_table();
        let sql = format!(
            "INSERT INTO {table}(ip,last_used_at,next_at,failures,last_error,updated_at) VALUES($1,now(),$2,1,$3,now()) ON CONFLICT(ip) DO UPDATE SET last_used_at=now(),next_at=greatest(coalesce({table}.next_at,'epoch'::timestamptz),EXCLUDED.next_at),failures={table}.failures+1,last_error=EXCLUDED.last_error,updated_at=now()"
        );
        if let Err(err) = self.client.execute(&sql, &[&exit_ip, &next, &code]).await {
            tracing::warn!(error = %err, provider = provider.label(), carrier_exit_ip = exit_ip, "risk carrier state write failed");
        }
        tracing::warn!(
            provider = provider.label(),
            carrier_exit_ip = exit_ip,
            code,
            scope = "carrier-exit",
            cooldown_seconds = cooldown.as_secs(),
            next_at = %next.to_rfc3339(),
            "risk carrier exit cooled down"
        );
    }

    async fn query_risk_via_carrier(&self, slot: &RiskSlot, target: &str) -> RiskOutcome {
        let provider = slot.provider;
        let label = provider.label();
        let policy = &slot.policy;
        let items = match carrier_items(&self.client, provider, 12, target).await {
            Ok(items) => items,
            Err(err) => {
                tracing::warn!(error = %err, provider = label, target, "risk carrier selection failed");
                return RiskOutcome::CarrierUnavailable("no-carrier".into());
            }
        };
        if items.is_empty() {
            tracing::warn!(
                provider = label,
                target,
                scope = "local",
                "risk carrier selection empty"
            );
            return RiskOutcome::CarrierUnavailable("no-carrier".into());
        }
        let mut exit_ips = Vec::with_capacity(items.len());
        let mut batch_items = Vec::with_capacity(items.len());
        for (exit_ip, item) in items {
            exit_ips.push(exit_ip);
            batch_items.push(item);
        }
        let batch = match Batch::start(&batch_items, carrier_port_base(), Some(Engine::Mihomo))
            .await
        {
            Ok(batch) => batch,
            Err(err) => {
                tracing::warn!(error = ?err, provider = label, target, scope = "local", "risk carrier kernel start failed");
                return RiskOutcome::CarrierUnavailable("carrier-failed".into());
            }
        };
        let mut last_error = String::from("carrier-failed");
        let mut failed_codes: Vec<String> = Vec::new();
        for (index, item) in batch_items.iter().enumerate() {
            let exit_ip = exit_ips.get(index).map(String::as_str).unwrap_or("");
            let Some(proxy_url) = batch.proxy_url(index) else {
                continue;
            };
            let started = Instant::now();
            let http = match kernel::build_client(&proxy_url, Duration::from_secs(10)).await {
                Ok(http) => http,
                Err(err) => {
                    tracing::warn!(error = %err, provider = label, carrier = %item.identity, carrier_exit_ip = exit_ip, target, "risk carrier client failed");
                    last_error = "carrier-failed".into();
                    failed_codes.push(last_error.clone());
                    continue;
                }
            };
            let result = match provider {
                RiskProvider::Ippure => IppureClient::with_http(self.risk.origin(), http)
                    .query(target)
                    .await
                    .map(|risk| (risk, None)),
                RiskProvider::IpFinal => {
                    let client = IpFinalClient::with_http(
                        self.ipfinal.origin(),
                        self.ipfinal.site_origin(),
                        http,
                    );
                    client
                        .query(target)
                        .await
                        .map(|outcome| (outcome.risk, Some(outcome.detail)))
                }
            };
            match result {
                Ok((risk, detail)) => {
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    self.mark_carrier_success(provider, exit_ip).await;
                    tracing::info!(
                        provider = label,
                        carrier = %item.identity,
                        carrier_exit_ip = exit_ip,
                        target,
                        elapsed_ms,
                        "risk carrier query succeeded"
                    );
                    return RiskOutcome::Success {
                        risk,
                        detail,
                        mode: "carrier",
                    };
                }
                Err(err) => {
                    tracing::warn!(
                        provider = label,
                        carrier = %item.identity,
                        carrier_exit_ip = exit_ip,
                        attempt = index + 1,
                        target,
                        code = %err.code,
                        detail = %err.detail,
                        retry_after_seconds = err.retry_after.map(|d| d.as_secs()),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "risk carrier query failed"
                    );
                    last_error = err.code.clone();
                    match risk_error_scope(&err.code) {
                        ErrorScope::Target => {
                            self.mark_carrier_success(provider, exit_ip).await;
                            tracing::warn!(provider = label, target, code = %err.code, detail = %err.detail, scope = "target", "risk provider rejected target data");
                            return RiskOutcome::TargetFailed(err.code);
                        }
                        ErrorScope::Provider => {
                            tracing::warn!(provider = label, target, code = %err.code, detail = %err.detail, scope = "provider", "risk provider-level failure");
                            return RiskOutcome::ProviderFailed(err.code);
                        }
                        ErrorScope::Carrier => {
                            failed_codes.push(err.code.clone());
                            self.mark_carrier_failure(
                                provider,
                                policy,
                                exit_ip,
                                &err.code,
                                err.retry_after,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        if policy.allow_direct && is_transport_code(&last_error) {
            let started = Instant::now();
            let direct = match provider {
                RiskProvider::Ippure => IppureClient::new(self.risk.origin())
                    .query(target)
                    .await
                    .map(|risk| (risk, None)),
                RiskProvider::IpFinal => self
                    .ipfinal
                    .unproxied()
                    .query(target)
                    .await
                    .map(|outcome| (outcome.risk, Some(outcome.detail))),
            };
            match direct {
                Ok((risk, detail)) => {
                    tracing::info!(
                        provider = label,
                        target,
                        query_mode = "direct",
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "risk direct fallback succeeded"
                    );
                    return RiskOutcome::Success {
                        risk,
                        detail,
                        mode: "direct",
                    };
                }
                Err(err) => {
                    tracing::warn!(provider = label, target, code = %err.code, detail = %err.detail, elapsed_ms = started.elapsed().as_millis() as u64, "risk direct fallback failed");
                    return match risk_error_scope(&err.code) {
                        ErrorScope::Target => RiskOutcome::TargetFailed(err.code),
                        _ => RiskOutcome::ProviderFailed(err.code),
                    };
                }
            }
        }
        if all_carriers_blocked(&failed_codes) {
            tracing::warn!(
                provider = label,
                target,
                code = %last_error,
                carriers = failed_codes.len(),
                codes = ?failed_codes,
                scope = "provider",
                "risk provider rejected every sampled carrier"
            );
            return RiskOutcome::ProviderFailed(last_error);
        }
        tracing::warn!(
            provider = label,
            target,
            code = %last_error,
            carriers = failed_codes.len(),
            codes = ?failed_codes,
            scope = "carrier-pool",
            "risk carriers unavailable"
        );
        RiskOutcome::CarrierUnavailable(last_error)
    }

    async fn attempt_risk(&self, slot: &RiskSlot, target: &str) -> RiskAttempt {
        let provider = slot.provider;
        let _guard = slot.lock.lock().await;
        let wait = {
            let next = slot.next.lock().await;
            next.saturating_duration_since(Instant::now())
        };
        let ready = if wait > Duration::from_secs(10) {
            false
        } else {
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
            before_provider(&self.client, provider.key()).await.is_ok()
        };
        if !ready {
            return RiskAttempt::Deferred {
                code: "quota-cooldown".into(),
            };
        }
        match self.query_risk_via_carrier(slot, target).await {
            RiskOutcome::Success { risk, detail, mode } => {
                *slot.next.lock().await = Instant::now() + Duration::from_millis(1500);
                let next = Utc::now() + chrono::Duration::milliseconds(1500);
                let _ = after_provider(&self.client, provider.key(), next).await;
                RiskAttempt::Success {
                    risk,
                    detail,
                    mode: mode.to_string(),
                }
            }
            RiskOutcome::TargetFailed(code) => {
                // The provider answered; keep normal spacing and let this
                // target consume its own retry budget.
                *slot.next.lock().await = Instant::now() + Duration::from_millis(1500);
                let next = Utc::now() + chrono::Duration::milliseconds(1500);
                let _ = after_provider(&self.client, provider.key(), next).await;
                tracing::warn!(provider = provider.label(), target, code = %code, scope = "target", "risk target rejected; retry deferred");
                RiskAttempt::TargetFailed(code)
            }
            RiskOutcome::ProviderFailed(code) => {
                *slot.next.lock().await = Instant::now() + Duration::from_secs(1800);
                let next = Utc::now() + chrono::Duration::seconds(1800);
                let _ = after_provider(&self.client, provider.key(), next).await;
                tracing::warn!(provider = provider.label(), target, code = %code, scope = "provider", next_at = %next.to_rfc3339(), "risk provider global cooldown started");
                RiskAttempt::Deferred { code }
            }
            RiskOutcome::CarrierUnavailable(code) => {
                // No provider answer was obtained; do not consume the target's
                // retry slot and do not cool the provider.
                *slot.next.lock().await = Instant::now() + Duration::from_secs(60);
                tracing::warn!(provider = provider.label(), target, code = %code, scope = "execution", retry_seconds = 60, "risk carriers unavailable; target deferred");
                RiskAttempt::Deferred { code }
            }
        }
    }

    async fn lookup(&self, candidate: &Candidate) -> Lookup {
        let mut lookup = Lookup {
            evidence: Vec::new(),
            risk: None,
            risk_error: String::new(),
            risk_attempted: false,
            query_mode: String::new(),
            ipfinal: None,
            ipfinal_error: String::new(),
            ipfinal_attempted: false,
            country: String::new(),
        };
        if candidate.classification_missing {
            lookup.evidence = self.classification.lookup(&candidate.ip).await;
        }
        if candidate.risk_missing {
            // Both sources are queried: IPPure stays the primary field source,
            // IPFinal is stored alongside it as an independent second opinion.
            match self.attempt_risk(&self.ippure_slot, &candidate.ip).await {
                RiskAttempt::Success { risk, mode, .. } => {
                    lookup.risk_attempted = true;
                    lookup.query_mode = mode;
                    lookup.risk = Some(risk);
                }
                RiskAttempt::TargetFailed(code) => {
                    lookup.risk_attempted = true;
                    lookup.risk_error = code;
                }
                RiskAttempt::Deferred { code } => {
                    lookup.risk_error = code;
                }
            }
            match self.attempt_risk(&self.ipfinal_slot, &candidate.ip).await {
                RiskAttempt::Success { risk, detail, mode } => {
                    lookup.ipfinal_attempted = true;
                    let mut detail = detail.unwrap_or_default();
                    detail.query_mode = mode;
                    lookup.ipfinal = Some(IpFinalResult { risk, detail });
                }
                RiskAttempt::TargetFailed(code) => {
                    lookup.ipfinal_attempted = true;
                    lookup.ipfinal_error = code;
                }
                RiskAttempt::Deferred { code } => {
                    lookup.ipfinal_error = code;
                }
            }
        }
        let risk_country = lookup
            .risk
            .as_ref()
            .or_else(|| lookup.ipfinal.as_ref().map(|result| &result.risk))
            .map(|risk| risk.country.as_str())
            .unwrap_or("");
        if candidate.country_missing && risk_country.is_empty() {
            let _guard = self.geo_lock.lock().await;
            let wait = {
                let next = self.geo_next.lock().await;
                next.saturating_duration_since(Instant::now())
            };
            let ready = if wait > Duration::from_secs(10) {
                false
            } else {
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
                before_provider(&self.client, "geolocation").await.is_ok()
            };
            if ready {
                match geolocation_lookup(&candidate.ip).await {
                    Ok(country) => {
                        *self.geo_next.lock().await = Instant::now() + Duration::from_secs(2);
                        let next = Utc::now() + chrono::Duration::seconds(2);
                        let _ = after_provider(&self.client, "geolocation", next).await;
                        lookup.country = country;
                    }
                    Err(_) => {
                        *self.geo_next.lock().await = Instant::now() + Duration::from_secs(1800);
                        let next = Utc::now() + chrono::Duration::seconds(1800);
                        let _ = after_provider(&self.client, "geolocation", next).await;
                    }
                }
            }
        }
        lookup
    }
}

async fn geolocation_lookup(target: &str) -> Result<String, ()> {
    let ip: std::net::IpAddr = target.parse().map_err(|_| ())?;
    let target = ip.to_string();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ())?;
    let response = client
        .get(format!("https://ipwho.is/{target}"))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| ())?;
    if response.status().is_success() {
        if let Ok(body) = response.json::<Value>().await {
            let returned: std::net::IpAddr = body
                .get("ip")
                .and_then(Value::as_str)
                .and_then(|value| value.parse().ok())
                .ok_or(())?;
            if returned == ip && body.get("success").and_then(Value::as_bool) == Some(true) {
                if let Some(code) = body.get("country_code").and_then(Value::as_str) {
                    let code = code.trim().to_ascii_uppercase();
                    if code.len() == 2 && code.chars().all(|c| c.is_ascii_uppercase()) {
                        return Ok(code);
                    }
                }
            }
        }
    }
    let response = client
        .get(format!(
            "http://ip-api.com/json/{target}?fields=status,query,countryCode"
        ))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|_| ())?;
    if !response.status().is_success() {
        return Err(());
    }
    let body: Value = response.json().await.map_err(|_| ())?;
    let returned: std::net::IpAddr = body
        .get("query")
        .and_then(Value::as_str)
        .and_then(|value| value.parse().ok())
        .ok_or(())?;
    if returned != ip || body.get("status").and_then(Value::as_str) != Some("success") {
        return Err(());
    }
    let code = body
        .get("countryCode")
        .and_then(Value::as_str)
        .ok_or(())?
        .trim()
        .to_ascii_uppercase();
    if code.len() == 2 && code.chars().all(|c| c.is_ascii_uppercase()) {
        Ok(code)
    } else {
        Err(())
    }
}

fn classification_json(result: &ipcheck::Result) -> Value {
    json!({
        "version": result.version,
        "ip": result.ip,
        "checkedAt": result.checked_at,
        "state": result.state,
        "types": result.types,
        "evidence": result.evidence,
    })
}

fn previous_evidence(previous: &Value) -> Vec<Evidence> {
    previous
        .pointer("/classification/evidence")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<Evidence>(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

fn merge(candidate: &Candidate, lookup: &mut Lookup, now: DateTime<Utc>) -> Value {
    let mut value = candidate.previous.as_object().cloned().unwrap_or_default();
    value.insert("ip".into(), Value::String(candidate.ip.clone()));
    let stamp = now.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    if value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
    {
        value.insert("status".into(), Value::String("error".into()));
        value.insert("error".into(), Value::String("IP 风险属性待查询".into()));
    }
    let ippure = lookup.risk.as_ref().filter(|risk| risk.ip == candidate.ip);
    let ipfinal = lookup
        .ipfinal
        .as_ref()
        .filter(|result| result.risk.ip == candidate.ip);
    // Per-provider attempt bookkeeping stays independent from which provider
    // supplies the shared (primary) fields.
    if ippure.is_none() && lookup.risk_attempted {
        // A real IPPure request for this IP failed. Record it so the row is not
        // treated as "never attempted" after a restart or provider recovery.
        value.insert("riskQueryAttemptAt".into(), Value::String(stamp.clone()));
        value.insert("riskQueryStatus".into(), Value::String("error".into()));
        value.insert(
            "riskQueryError".into(),
            Value::String(lookup.risk_error.clone()),
        );
    }
    if let Some(result) = ipfinal {
        let mut detail = result.detail.clone();
        detail.checked_at = stamp.clone();
        value.insert(
            "ipfinal".into(),
            serde_json::to_value(&detail).unwrap_or(Value::Null),
        );
        value.insert("ipfinalQueryAttemptAt".into(), Value::String(stamp.clone()));
        value.insert("ipfinalQueryStatus".into(), Value::String("success".into()));
        value.insert("ipfinalQueryError".into(), Value::String(String::new()));
        if lookup.evidence.iter().all(|e| e.provider != "ipfinal") {
            lookup.evidence.push(ipcheck::ipfinal_evidence(
                &candidate.ip,
                &result.risk.attributes,
                &stamp,
            ));
        }
    } else if lookup.ipfinal_attempted {
        // IPFinal answered for this target but the data was unusable.
        value.remove("ipfinal");
        value.insert("ipfinalQueryAttemptAt".into(), Value::String(stamp.clone()));
        value.insert("ipfinalQueryStatus".into(), Value::String("error".into()));
        value.insert(
            "ipfinalQueryError".into(),
            Value::String(lookup.ipfinal_error.clone()),
        );
    }
    // IPPure supplies the shared fields when it answered; IPFinal fills them
    // when IPPure did not.
    let (primary, primary_mode, primary_provider): (Option<&IppureResult>, String, &str) =
        match (ippure, ipfinal) {
            (Some(risk), _) => (Some(risk), lookup.query_mode.clone(), "ippure"),
            (None, Some(result)) => (
                Some(&result.risk),
                result.detail.query_mode.clone(),
                "ipfinal",
            ),
            _ => (None, String::new(), ""),
        };
    if let Some(risk) = primary {
        value.insert("status".into(), Value::String("success".into()));
        value.insert("error".into(), Value::String(String::new()));
        value.insert("failureStage".into(), Value::String(String::new()));
        if !risk.asn.is_empty() {
            value.insert("asn".into(), Value::String(risk.asn.clone()));
        }
        if !risk.asn_organization.is_empty() {
            value.insert(
                "asnOrganization".into(),
                Value::String(risk.asn_organization.clone()),
            );
        }
        if !risk.source.is_empty() {
            value.insert("source".into(), Value::String(risk.source.clone()));
        }
        if value
            .get("country")
            .and_then(Value::as_str)
            .unwrap_or("")
            .is_empty()
            && !risk.country.is_empty()
        {
            value.insert("country".into(), Value::String(risk.country.clone()));
        }
        let mut attributes: Vec<String> = value
            .get("attributes")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        attributes.extend(risk.attributes.clone());
        value.insert("attributes".into(), json!(attributes));
        value.insert("score".into(), json!(risk.score));
        value.insert("label".into(), Value::String(risk.label.clone()));
        if let (Some(human), Some(bot)) = (risk.human_percent, risk.bot_percent) {
            value.insert("humanPercent".into(), json!(human));
            value.insert("botPercent".into(), json!(bot));
            value.insert(
                "trafficRatioStatus".into(),
                Value::String(risk.traffic_ratio_status.clone()),
            );
            value.insert(
                "trafficRatioError".into(),
                Value::String(risk.traffic_ratio_error.clone()),
            );
            value.insert("trafficRatioCheckedAt".into(), Value::String(stamp.clone()));
        }
        value.insert("checkedAt".into(), Value::String(stamp.clone()));
        value.insert("riskQueryCheckedAt".into(), Value::String(stamp.clone()));
        value.insert("queryMode".into(), Value::String(primary_mode));
        value.insert(
            "riskProvider".into(),
            Value::String(primary_provider.to_string()),
        );
        if primary_provider == "ippure" {
            value.insert("riskQueryAttemptAt".into(), Value::String(stamp.clone()));
            value.insert("riskQueryStatus".into(), Value::String("success".into()));
            value.insert("riskQueryError".into(), Value::String(String::new()));
        }
        if lookup.evidence.iter().all(|e| e.provider != "ippure") {
            lookup.evidence.push(ipcheck::ippure_evidence(
                &candidate.ip,
                &risk.attributes,
                &stamp,
            ));
        }
    }
    if value
        .get("country")
        .and_then(Value::as_str)
        .unwrap_or("")
        .is_empty()
        && lookup.country.len() == 2
    {
        value.insert("country".into(), Value::String(lookup.country.clone()));
    }
    // Recompute the classification when its inputs were missing or when the
    // second risk source (IPFinal) just contributed fresh type evidence, so
    // existing rows also pick up the IPFinal row in the type table/vote.
    let fresh_vote = lookup
        .evidence
        .iter()
        .any(|e| e.provider == "ipfinal" && e.query_status == "success" && e.ip == candidate.ip);
    if candidate.classification_missing || fresh_vote {
        let evidence: Vec<Evidence> = lookup
            .evidence
            .iter()
            .filter(|e| e.query_status == "success" && e.ip == candidate.ip)
            .cloned()
            .collect();
        if !evidence.is_empty() {
            let mut all = previous_evidence(&candidate.previous);
            all.extend(evidence);
            let votes = ipcheck::score(&candidate.ip, &all, now);
            if !votes.types.is_empty() {
                value.insert("classification".into(), classification_json(&votes));
                value.insert(
                    "attributes".into(),
                    json!(votes.attributes(&{
                        let original: Vec<String> = value
                            .get("attributes")
                            .and_then(Value::as_array)
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(|v| v.as_str().map(String::from))
                                    .collect::<Vec<String>>()
                            })
                            .unwrap_or_default();
                        original
                    })),
                );
            }
        }
    }
    if candidate.ip.contains(':') {
        value.insert("addressFamily".into(), json!(6));
        if value.get("status").and_then(Value::as_str) != Some("success") {
            value.insert("status".into(), Value::String("unsupported".into()));
            value.insert(
                "failureStage".into(),
                Value::String("unsupported-ipv6".into()),
            );
            value.insert(
                "error".into(),
                Value::String("IPv6 风险评分暂不支持".into()),
            );
        }
    }
    Value::Object(value)
}

async fn save(
    client: &mut tokio_postgres::Client,
    candidate: &Candidate,
    lookup: &Lookup,
    retry: Duration,
) -> Result<(), String> {
    let data = has_data(lookup, &candidate.ip);
    let deferred = risk_deferred(candidate, lookup);
    let failed_risk = risk_failed(candidate, lookup);
    if !data && !failed_risk {
        return Ok(());
    }
    let tx = client
        .transaction()
        .await
        .map_err(|err| format!("begin: {err}"))?;
    let eligible_sql = format!(
        "SELECT n.identity FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) WHERE e.ip=$1 AND {ELIGIBLE} ORDER BY n.identity LIMIT 1 FOR SHARE OF n,e"
    );
    let selected: Option<String> = tx
        .query_opt(&eligible_sql, &[&candidate.ip])
        .await
        .map_err(|err| format!("selected exit: {err}"))?
        .map(|row| row.get(0));
    if selected.is_none() {
        return Ok(());
    }
    let previous: Option<Value> = tx
        .query_opt(
            "SELECT payload FROM node_explorer_ip_attributes WHERE ip=$1 FOR UPDATE",
            &[&candidate.ip],
        )
        .await
        .map_err(|err| format!("previous attributes: {err}"))?
        .map(|row| row.get(0));
    let mut candidate = candidate.clone();
    if let Some(previous) = previous {
        candidate.previous = previous;
    }
    if let Some(previous_ip) = candidate.previous.get("ip").and_then(Value::as_str) {
        if !previous_ip.is_empty() && previous_ip != candidate.ip {
            candidate.previous = Value::Object(Map::new());
        }
    }
    let now = Utc::now();
    let mut lookup = lookup.clone();
    let value = merge(&candidate, &mut lookup, now);
    if data || failed_risk {
        tx.execute(
            "INSERT INTO node_explorer_ip_attributes(ip,checked_at,payload) VALUES($1,$2,$3) ON CONFLICT(ip) DO UPDATE SET checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload",
            &[&candidate.ip, &now, &value],
        )
        .await
        .map_err(|err| format!("attributes upsert: {err}"))?;
    }
    if data {
        tx.execute(
            "UPDATE node_explorer_exits e SET pinned_attributes=$2 FROM node_explorer_node_registry n WHERE e.identity=n.identity AND e.ip=$1 AND n.available AND e.payload->>'verified'='true' AND ($2::jsonb->>'status'='success' OR jsonb_array_length(coalesce($2::jsonb->'classification'->'types','[]'::jsonb))>0)",
            &[&candidate.ip, &value],
        )
        .await
        .map_err(|err| format!("pinned attributes: {err}"))?;
    }
    if !deferred {
        let next =
            now + chrono::Duration::from_std(retry).unwrap_or_else(|_| chrono::Duration::hours(1));
        tx.execute(
            "INSERT INTO node_explorer_attribute_attempts VALUES($1,$2,$3) ON CONFLICT(ip) DO UPDATE SET checked_at=EXCLUDED.checked_at,next_at=EXCLUDED.next_at",
            &[&candidate.ip, &now, &next],
        )
        .await
        .map_err(|err| format!("attempt upsert: {err}"))?;
    }
    tx.commit().await.map_err(|err| format!("commit: {err}"))?;
    Ok(())
}

pub async fn heartbeat(client: &tokio_postgres::Client, running: bool) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('exit-attributes',now(),$1) ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=EXCLUDED.payload",
            &[&json!({
                "running": running,
                "error": "",
                "peakRssMb": crate::runtime::peak_rss_mb(),
            })],
        )
        .await
        .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

pub async fn run() -> Result<(), String> {
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    crate::store::ensure_schema(&pool).await?;
    let owner = acquire(&pool).await?;
    let client = pool.settings().dedicated("node-attributes-client").await?;
    let saver = pool.settings().dedicated("node-attributes-saver").await?;
    let cfg = Config::from_env();
    let shared = Arc::new(Shared {
        enricher: Enricher {
            classification: ipcheck::Client::from_env(),
            risk: Arc::new(IppureClient::from_env()),
            ipfinal: Arc::new(IpFinalClient::from_env()),
            client,
            ippure_slot: RiskSlot {
                provider: RiskProvider::Ippure,
                policy: cfg.carrier_policy,
                lock: Mutex::new(()),
                next: Mutex::new(Instant::now()),
            },
            ipfinal_slot: RiskSlot {
                provider: RiskProvider::IpFinal,
                policy: cfg.ipfinal_policy,
                lock: Mutex::new(()),
                next: Mutex::new(Instant::now()),
            },
            geo_lock: Mutex::new(()),
            geo_next: Mutex::new(Instant::now()),
        },
        saver: Mutex::new(saver),
        failed: Mutex::new(HashMap::new()),
        inflight: Inflight::default(),
        semaphore: Arc::new(Semaphore::new(cfg.workers)),
    });
    heartbeat(&owner, true).await?;
    let mut last_beat = Instant::now();
    loop {
        tokio::time::sleep(cfg.poll).await;
        // The poll loop is 1s; writing service_status every tick was ~86k
        // low-value row updates per day. The API health window is 30s, so
        // 15s keeps the service visible with a 5.7k/day write budget.
        if last_beat.elapsed() >= Duration::from_secs(15) {
            let _ = heartbeat(&owner, true).await;
            last_beat = Instant::now();
        }
        if shared.semaphore.available_permits() == 0 {
            continue;
        }
        let now = Instant::now();
        let mut failed = shared.failed.lock().await;
        failed.retain(|_, until| now < *until);
        let limit = (cfg.workers * 2 + failed.len()) as i64;
        drop(failed);
        // Risk-only candidates stay eligible while either provider can still
        // be queried. Mirror before_provider's 10s threshold so in-process
        // backoffs (carrier-pool failure, provider cooldown) also stop
        // fetching risk-only candidates.
        let (ippure_ready, ipfinal_ready) =
            risk_providers_ready(&owner).await.unwrap_or_else(|err| {
                tracing::warn!(error = %err, "provider readiness unavailable");
                // Each actual request still goes through before_provider.
                (true, true)
            });
        let ippure_waiting = {
            let next = shared.enricher.ippure_slot.next.lock().await;
            next.saturating_duration_since(Instant::now()) > Duration::from_secs(10)
        };
        let ipfinal_waiting = {
            let next = shared.enricher.ipfinal_slot.next.lock().await;
            next.saturating_duration_since(Instant::now()) > Duration::from_secs(10)
        };
        let allow_risk_waiting =
            (ippure_ready && !ippure_waiting) || (ipfinal_ready && !ipfinal_waiting);
        let candidates = match due(&owner, limit, allow_risk_waiting).await {
            Ok(candidates) => candidates,
            Err(err) => {
                tracing::error!(error = %err, "attributes due failed");
                continue;
            }
        };
        for candidate in candidates {
            {
                let failed = shared.failed.lock().await;
                if failed.get(&candidate.ip).is_some_and(|until| now < *until) {
                    continue;
                }
            }
            let Ok(permit) = shared.semaphore.clone().try_acquire_owned() else {
                break;
            };
            // Claim the IP across scheduling cycles: a task that is still in
            // flight keeps its target eligible in the database until it saves.
            if !shared.inflight.claim(&candidate.ip) {
                drop(permit);
                continue;
            }
            let state = shared.clone();
            tokio::spawn(async move {
                let _inflight = InflightGuard {
                    shared: state.clone(),
                    ip: candidate.ip.clone(),
                };
                if !current(&state.enricher.client, &candidate.ip)
                    .await
                    .unwrap_or(false)
                {
                    return;
                }
                let lookup = state.enricher.lookup(&candidate).await;
                let data = has_data(&lookup, &candidate.ip);
                let deferred = risk_deferred(&candidate, &lookup);
                let attempted = lookup.risk_attempted || lookup.ipfinal_attempted;
                if !data && !attempted {
                    // Risk was deferred by provider cooldown or missing carriers
                    // rather than tried for this IP. Do not consume its retry
                    // slot for six hours; only back off briefly while other
                    // components are still missing.
                    let delay = if deferred {
                        Duration::from_secs(60)
                    } else {
                        cfg.retry
                    };
                    state
                        .failed
                        .lock()
                        .await
                        .insert(candidate.ip.clone(), Instant::now() + delay);
                    drop(permit);
                    return;
                }
                let mut saver = state.saver.lock().await;
                if let Err(err) = save(&mut *saver, &candidate, &lookup, cfg.retry).await {
                    tracing::warn!(error = %err, ip = candidate.ip, "attributes save failed");
                }
                drop(saver);
                if deferred {
                    // Free enrichment may have saved partial data while
                    // IPPure is cooling down; keep the next free-provider
                    // retry from spinning on every poll tick.
                    state.failed.lock().await.insert(
                        candidate.ip.clone(),
                        Instant::now() + Duration::from_secs(60),
                    );
                }
                drop(permit);
            });
        }
    }
}

struct Shared {
    enricher: Enricher,
    saver: Mutex<tokio_postgres::Client>,
    failed: Mutex<HashMap<String, Instant>>,
    inflight: Inflight,
    semaphore: Arc<Semaphore>,
}

/// Targets currently being processed, shared across scheduling cycles.
#[derive(Default)]
struct Inflight {
    ips: std::sync::Mutex<HashSet<String>>,
}

impl Inflight {
    fn claim(&self, ip: &str) -> bool {
        let mut ips = self.ips.lock().unwrap_or_else(|err| err.into_inner());
        ips.insert(ip.to_string())
    }

    fn release(&self, ip: &str) {
        let mut ips = self.ips.lock().unwrap_or_else(|err| err.into_inner());
        ips.remove(ip);
    }
}

/// Releases the cross-cycle claim even when a task returns early or panics.
struct InflightGuard {
    shared: Arc<Shared>,
    ip: String,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.shared.inflight.release(&self.ip);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate() -> Candidate {
        Candidate {
            ip: "198.51.100.10".into(),
            previous: json!({
                "ip": "198.51.100.10",
                "country": "US",
                "status": "error",
                "error": "IP 风险属性待查询"
            }),
            classification_missing: false,
            risk_missing: true,
            country_missing: false,
        }
    }

    fn lookup(attempted: bool, code: &str) -> Lookup {
        Lookup {
            evidence: Vec::new(),
            risk: None,
            risk_error: code.into(),
            risk_attempted: attempted,
            query_mode: String::new(),
            ipfinal: None,
            ipfinal_error: String::new(),
            ipfinal_attempted: false,
            country: String::new(),
        }
    }

    fn ipfinal_result(ip: &str, mode: &str) -> IpFinalResult {
        IpFinalResult {
            risk: IppureResult {
                ip: ip.into(),
                asn: "AS7713".into(),
                asn_organization: "PT Telekomunikasi Indonesia".into(),
                source: "原生IP".into(),
                attributes: vec!["住宅IP".into()],
                human_percent: Some(86.37),
                bot_percent: Some(13.63),
                traffic_ratio_status: "available".into(),
                score: 47.0,
                label: "轻度风险".into(),
                country: "ID".into(),
                ..Default::default()
            },
            detail: IpFinalDetail {
                purity: 53.0,
                level: "低风险".into(),
                band: "low".into(),
                ip_type: "residential".into(),
                is_native: Some(true),
                human_ratio: Some(86.37),
                factors: vec![crate::collector::ipfinal::IpFinalFactor {
                    key: "proxy".into(),
                    hit: 1,
                    total: 5,
                }],
                blacklists: vec!["Spamhaus DROP".into()],
                updated_at: "2026-12-27T02:52:47.566Z".into(),
                checked_at: String::new(),
                query_mode: mode.into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn failed_risk_attempt_is_recorded_without_losing_placeholder() {
        let candidate = candidate();
        let mut lookup = lookup(true, "incomplete-data");
        assert!(risk_failed(&candidate, &lookup));
        assert!(!risk_deferred(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], "IP 风险属性待查询");
        assert_eq!(value["country"], "US");
        assert_eq!(value["riskQueryStatus"], "error");
        assert_eq!(value["riskQueryError"], "incomplete-data");
        assert!(value.get("riskQueryAttemptAt").is_some());
    }

    #[test]
    fn provider_cooldown_does_not_consume_risk_attempt() {
        let candidate = candidate();
        let mut lookup = lookup(false, "quota-cooldown");
        assert!(risk_deferred(&candidate, &lookup));
        assert!(!risk_failed(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "error");
        assert_eq!(value["country"], "US");
        assert!(value.get("riskQueryAttemptAt").is_none());
        assert!(value.get("riskQueryStatus").is_none());
    }

    #[test]
    fn provider_cooldown_gates_risk_only_candidates() {
        let gate = format!("AND NOT {}", risk_only());
        let waiting = due_sql(false);
        assert!(waiting.contains(&gate));
        assert!(waiting.contains("riskQueryAttemptAt"));
        let ready = due_sql(true);
        assert!(!ready.contains(&gate));
    }

    #[test]
    fn successful_carrier_risk_records_query_mode() {
        let candidate = candidate();
        let mut lookup = lookup(true, "");
        lookup.query_mode = "carrier".into();
        lookup.risk = Some(IppureResult {
            ip: candidate.ip.clone(),
            ..Default::default()
        });
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "success");
        assert_eq!(value["queryMode"], "carrier");
        assert_eq!(value["riskProvider"], "ippure");
    }

    #[test]
    fn ipfinal_fills_primary_fields_when_ippure_attempt_failed() {
        let candidate = candidate();
        let mut lookup = lookup(true, "http-500");
        lookup.ipfinal_attempted = true;
        lookup.ipfinal = Some(ipfinal_result(&candidate.ip, "carrier"));
        assert!(has_data(&lookup, &candidate.ip));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "success");
        assert_eq!(value["riskProvider"], "ipfinal");
        assert_eq!(value["queryMode"], "carrier");
        assert_eq!(value["score"], 47.0);
        assert_eq!(value["label"], "轻度风险");
        assert_eq!(value["asn"], "AS7713");
        assert_eq!(value["source"], "原生IP");
        assert_eq!(value["humanPercent"], 86.37);
        assert_eq!(value["botPercent"], 13.63);
        assert_eq!(value["ipfinal"]["purity"], 53.0);
        assert_eq!(value["ipfinal"]["level"], "低风险");
        assert_eq!(value["ipfinal"]["factors"][0]["key"], "proxy");
        assert_eq!(value["ipfinalQueryStatus"], "success");
        assert!(value.get("ipfinalQueryAttemptAt").is_some());
        // IPPure's real failure stays recorded on its own attempt fields.
        assert_eq!(value["riskQueryStatus"], "error");
        assert_eq!(value["riskQueryError"], "http-500");
        let evidence = lookup
            .evidence
            .iter()
            .find(|e| e.provider == "ipfinal")
            .expect("ipfinal evidence");
        assert_eq!(evidence.query_status, "success");
        assert_eq!(evidence.asn_type, "isp");
        assert_eq!(evidence.outcome, "supports-residential");
    }

    #[test]
    fn ippure_keeps_primary_fields_and_ipfinal_is_stored_alongside() {
        let candidate = candidate();
        let mut lookup = lookup(true, "");
        lookup.query_mode = "carrier".into();
        lookup.risk = Some(IppureResult {
            ip: candidate.ip.clone(),
            score: 5.0,
            label: "极度纯净".into(),
            ..Default::default()
        });
        lookup.ipfinal_attempted = true;
        lookup.ipfinal = Some(ipfinal_result(&candidate.ip, "carrier"));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "success");
        assert_eq!(value["riskProvider"], "ippure");
        assert_eq!(value["score"], 5.0);
        assert_eq!(value["label"], "极度纯净");
        assert_eq!(value["riskQueryStatus"], "success");
        assert_eq!(value["ipfinal"]["purity"], 53.0);
        assert_eq!(value["ipfinalQueryStatus"], "success");
        let providers: Vec<&str> = lookup
            .evidence
            .iter()
            .map(|e| e.provider.as_str())
            .collect();
        assert!(providers.contains(&"ippure"), "{providers:?}");
        assert!(providers.contains(&"ipfinal"), "{providers:?}");
    }

    #[test]
    fn ipfinal_target_failure_consumes_retry_and_records_error() {
        let candidate = candidate();
        let mut lookup = lookup(false, "quota-cooldown");
        lookup.ipfinal_attempted = true;
        lookup.ipfinal_error = "incomplete-data".into();
        assert!(risk_failed(&candidate, &lookup));
        assert!(!risk_deferred(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "error");
        assert_eq!(value["ipfinalQueryStatus"], "error");
        assert_eq!(value["ipfinalQueryError"], "incomplete-data");
        assert!(value.get("ipfinalQueryAttemptAt").is_some());
        assert!(value.get("ipfinal").is_none());
        // IPPure was only cooling down, so it has no attempt record.
        assert!(value.get("riskQueryAttemptAt").is_none());
    }

    #[test]
    fn ipfinal_evidence_is_added_to_existing_classification_evidence() {
        let now = Utc::now();
        let checked =
            (now - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let candidate = Candidate {
            ip: "198.51.100.10".into(),
            previous: json!({
                "ip": "198.51.100.10",
                "status": "error",
                "classification": {
                    "version": 8,
                    "ip": "198.51.100.10",
                    "checkedAt": checked,
                    "state": "unknown",
                    "types": [{"provider": "ipinfo", "usageType": "机房IP"}],
                    "evidence": [{
                        "provider": "ipinfo",
                        "ip": "198.51.100.10",
                        "checkedAt": checked,
                        "usageType": "机房IP",
                        "outcome": "provider-conflict",
                        "queryStatus": "success"
                    }]
                }
            }),
            classification_missing: false,
            risk_missing: true,
            country_missing: false,
        };
        let mut lookup = lookup(true, "");
        lookup.ipfinal_attempted = true;
        lookup.ipfinal = Some(ipfinal_result(&candidate.ip, "carrier"));
        let value = merge(&candidate, &mut lookup, now);
        let types = value["classification"]["types"].as_array().unwrap();
        assert!(
            types.iter().any(|t| t["provider"] == "ipfinal"),
            "{types:?}"
        );
        assert!(types.iter().any(|t| t["provider"] == "ipinfo"), "{types:?}");
        let evidence = value["classification"]["evidence"].as_array().unwrap();
        assert!(
            evidence
                .iter()
                .any(|e| e["provider"] == "ipfinal" && e["queryStatus"] == "success")
        );
        assert_eq!(value["classification"]["state"], "residential");
    }

    #[test]
    fn both_providers_deferred_keeps_retry_slot() {
        let candidate = candidate();
        let mut lookup = lookup(false, "quota-cooldown");
        lookup.ipfinal_error = "no-carrier".into();
        assert!(risk_deferred(&candidate, &lookup));
        assert!(!risk_failed(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "error");
        assert!(value.get("riskQueryAttemptAt").is_none());
        assert!(value.get("ipfinalQueryAttemptAt").is_none());
    }

    fn policy() -> CarrierPolicy {
        CarrierPolicy {
            exit_fail_cooldown: Duration::from_secs(1800),
            exit_quota_cooldown: Duration::from_secs(21600),
            exit_block_cooldown: Duration::from_secs(1800),
            allow_direct: false,
        }
    }

    #[test]
    fn risk_error_scope_separates_carrier_target_and_provider() {
        for code in [
            "TIMEOUT",
            "TLS_ERROR",
            "DNS_ERROR",
            "CONNECTION_RESET",
            "NETWORK_ERROR",
            "upstream-quota",
            "http-403",
            "http-429",
            "upstream-refused",
            "signature-failed",
            "invalid-json",
            "pow-failed",
            "decrypt-failed",
        ] {
            assert_eq!(risk_error_scope(code), ErrorScope::Carrier, "{code}");
        }
        for code in [
            "incomplete-data",
            "ip-mismatch",
            "invalid-percentage",
            "request-failed",
            "unsupported-ipv6",
        ] {
            assert_eq!(risk_error_scope(code), ErrorScope::Target, "{code}");
        }
        for code in ["http-500", "http-502", "http-404", "other"] {
            assert_eq!(risk_error_scope(code), ErrorScope::Provider, "{code}");
        }
        for code in [
            "http-403",
            "http-429",
            "upstream-refused",
            "signature-failed",
            "invalid-json",
            "pow-failed",
            "decrypt-failed",
        ] {
            assert!(is_block_code(code), "{code}");
        }
        for code in ["NETWORK_ERROR", "upstream-quota"] {
            assert!(!is_block_code(code), "{code}");
        }
    }

    #[test]
    fn carrier_cooldown_uses_error_scope_and_retry_after() {
        let policy = policy();
        assert_eq!(
            carrier_cooldown(&policy, "upstream-quota", None),
            Duration::from_secs(21600)
        );
        assert_eq!(
            carrier_cooldown(&policy, "http-403", None),
            Duration::from_secs(1800)
        );
        assert_eq!(
            carrier_cooldown(&policy, "http-429", Some(Duration::from_secs(120))),
            Duration::from_secs(120)
        );
        assert_eq!(
            carrier_cooldown(&policy, "http-429", None),
            Duration::from_secs(1800)
        );
        // Retry-After is a lower bound even when it exceeds the quota cooldown.
        assert_eq!(
            carrier_cooldown(&policy, "http-429", Some(Duration::from_secs(12 * 3600))),
            Duration::from_secs(12 * 3600)
        );
        assert_eq!(
            carrier_cooldown(&policy, "NETWORK_ERROR", None),
            Duration::from_secs(1800)
        );
        assert_eq!(
            carrier_cooldown(&policy, "pow-failed", None),
            Duration::from_secs(1800)
        );
        assert_eq!(
            carrier_cooldown(&policy, "decrypt-failed", None),
            Duration::from_secs(1800)
        );
    }

    #[test]
    fn retry_deadline_handles_untrusted_large_waits() {
        let now = Utc::now();
        assert_eq!(
            retry_deadline(now, Duration::from_secs(60)),
            now + chrono::Duration::seconds(60)
        );
        assert_eq!(
            retry_deadline(now, Duration::from_secs(u64::MAX)),
            DateTime::<Utc>::MAX_UTC
        );
        assert!(retry_deadline(now, Duration::from_secs(10_000_000_000)) > now);
    }

    fn codes(items: &[&str]) -> Vec<String> {
        items.iter().map(|code| code.to_string()).collect()
    }

    #[test]
    fn only_all_blocking_carriers_escalate_to_provider_failure() {
        assert!(all_carriers_blocked(&codes(&[
            "http-403", "http-403", "http-403"
        ])));
        assert!(all_carriers_blocked(&codes(&["http-403", "http-429"])));
        for mixed in [
            &["http-403", "NETWORK_ERROR", "NETWORK_ERROR"][..],
            &["NETWORK_ERROR", "http-403", "NETWORK_ERROR"][..],
            &["http-403", "NETWORK_ERROR", "upstream-quota"][..],
            &["http-403", "carrier-failed"][..],
            &["NETWORK_ERROR", "NETWORK_ERROR", "NETWORK_ERROR"][..],
            &["upstream-quota", "upstream-quota"][..],
        ] {
            assert!(!all_carriers_blocked(&codes(mixed)), "{mixed:?}");
        }
        assert!(!all_carriers_blocked(&codes(&[])));
    }

    #[test]
    fn carrier_selection_dedupes_by_exit_ip_and_tracks_exit_state() {
        let sql = carrier_sql(RiskProvider::Ippure);
        assert!(sql.contains("DISTINCT ON (e.ip)"));
        assert!(sql.contains("node_explorer_ippure_carriers"));
        assert!(!sql.contains("node_explorer_ipfinal_carriers"));
        assert!(sql.contains("s.next_at IS NULL OR s.next_at<=now()"));
        assert!(sql.contains("e.ip<>$2"));
        assert!(sql.contains("ORDER BY e.ip,random()"));
        assert!(sql.contains("ORDER BY c.last_used_at ASC,random()"));
        let sql = carrier_sql(RiskProvider::IpFinal);
        assert!(sql.contains("node_explorer_ipfinal_carriers"));
        assert!(!sql.contains("node_explorer_ippure_carriers"));
        // Each provider keeps an independent carrier cooldown table.
        assert_ne!(
            RiskProvider::Ippure.carrier_table(),
            RiskProvider::IpFinal.carrier_table()
        );
        assert_ne!(RiskProvider::Ippure.key(), RiskProvider::IpFinal.key());
    }

    #[test]
    fn risk_unattempted_also_checks_ipfinal_attempt_stamp() {
        let sql = risk_unattempted();
        assert!(sql.contains("riskQueryAttemptAt"));
        assert!(sql.contains("ipfinalQueryAttemptAt"));
    }

    #[test]
    fn carrier_unavailable_does_not_consume_target_retry() {
        let candidate = candidate();
        let mut lookup = lookup(false, "no-carrier");
        assert!(risk_deferred(&candidate, &lookup));
        assert!(!risk_failed(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert!(value.get("riskQueryAttemptAt").is_none());
        assert!(value.get("riskQueryStatus").is_none());
    }

    #[test]
    fn inflight_claim_blocks_duplicate_dispatch_until_released() {
        let inflight = Inflight::default();
        assert!(inflight.claim("198.51.100.10"));
        assert!(!inflight.claim("198.51.100.10"));
        assert!(inflight.claim("198.51.100.11"));
        inflight.release("198.51.100.10");
        assert!(inflight.claim("198.51.100.10"));
    }
}
