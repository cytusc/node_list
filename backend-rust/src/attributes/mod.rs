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

/// IPv4 IPs without a recorded IPPure attempt. Legacy rows that only have a
/// country/classification placeholder must stay eligible even when an old
/// retry timestamp was written without ever calling IPPure.
fn risk_unattempted() -> String {
    "(position(':' in e.ip)=0 AND coalesce(a.payload->>'status','')<>'success' AND coalesce(a.payload->>'riskQueryAttemptAt','')='')"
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

async fn provider_waiting(client: &tokio_postgres::Client, provider: &str) -> Result<bool, String> {
    let next: Option<DateTime<Utc>> = client
        .query_opt(
            "SELECT next_at FROM node_explorer_attribute_limits WHERE provider=$1",
            &[&provider],
        )
        .await
        .map_err(|err| format!("provider limit: {err}"))?
        .map(|row| row.get(0));
    Ok(next.is_some_and(|next| next > Utc::now() + chrono::Duration::seconds(10)))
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
        "TIMEOUT"
            | "TLS_ERROR"
            | "DNS_ERROR"
            | "CONNECTION_RESET"
            | "NETWORK_ERROR"
            | "request-failed"
    )
}

async fn carrier_items(
    client: &tokio_postgres::Client,
    limit: i64,
) -> Result<Vec<BatchItem>, String> {
    let sql = format!(
        "SELECT n.identity,n.node FROM (SELECT DISTINCT ON (n.identity) n.identity,n.node FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) WHERE {ELIGIBLE} ORDER BY n.identity) n ORDER BY random() LIMIT $1"
    );
    let rows = client
        .query(&sql, &[&limit])
        .await
        .map_err(|err| format!("attributes carriers: {err}"))?;
    let mut items = Vec::new();
    for row in rows {
        let identity: String = row.get(0);
        let node: Value = row.get(1);
        if let Ok(proxy) = crate::domain::decode_proxy(&node) {
            items.push(BatchItem { identity, proxy });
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
    country: String,
}

fn has_data(lookup: &Lookup, ip: &str) -> bool {
    if lookup.risk.as_ref().is_some_and(|risk| risk.ip == ip) {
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

/// Risk is still missing because IPPure was not contacted (global cooldown).
fn risk_deferred(candidate: &Candidate, lookup: &Lookup) -> bool {
    candidate.risk_missing && !lookup.risk_attempted && lookup.risk.is_none()
}

/// Risk was actually requested for this IP and failed.
fn risk_failed(candidate: &Candidate, lookup: &Lookup) -> bool {
    candidate.risk_missing && lookup.risk_attempted && lookup.risk.is_none()
}

struct Enricher {
    classification: ipcheck::Client,
    risk: Arc<IppureClient>,
    client: tokio_postgres::Client,
    risk_lock: Mutex<()>,
    geo_lock: Mutex<()>,
    risk_next: Mutex<Instant>,
    geo_next: Mutex<Instant>,
}

impl Enricher {
    async fn query_risk_via_carrier(&self, target: &str) -> (Option<IppureResult>, String, String) {
        let items = match carrier_items(&self.client, 12).await {
            Ok(items) => items,
            Err(err) => {
                tracing::warn!(error = %err, "IPPure carrier selection failed");
                return (None, "no-carrier".into(), String::new());
            }
        };
        if items.is_empty() {
            return (None, "no-carrier".into(), String::new());
        }
        let batch = match Batch::start(items, carrier_port_base(), Some(Engine::Mihomo)).await {
            Ok(batch) => batch,
            Err(err) => {
                tracing::warn!(error = ?err, "IPPure carrier kernel start failed");
                return (None, "carrier-failed".into(), String::new());
            }
        };
        let mut last_error = String::from("carrier-failed");
        let mut carrier_independent = false;
        for index in 0..batch.items.len() {
            let Some(proxy_url) = batch.proxy_url(index) else {
                continue;
            };
            let http = match kernel::build_client(&proxy_url, Duration::from_secs(10)).await {
                Ok(http) => http,
                Err(err) => {
                    tracing::warn!(error = %err, carrier = %batch.items[index].identity, "IPPure carrier client failed");
                    last_error = "carrier-failed".into();
                    continue;
                }
            };
            let client = IppureClient::with_http(self.risk.origin(), http);
            match client.query(target).await {
                Ok(risk) => return (Some(risk), String::new(), "carrier".into()),
                Err(err) => {
                    tracing::warn!(carrier = %batch.items[index].identity, target, code = %err.code, "IPPure carrier query failed");
                    last_error = err.code.clone();
                    if !is_transport_code(&err.code) && err.code != "upstream-quota" {
                        carrier_independent = true;
                        break;
                    }
                }
            }
        }
        if !carrier_independent && is_transport_code(&last_error) {
            let direct = IppureClient::new(self.risk.origin());
            match direct.query(target).await {
                Ok(risk) => return (Some(risk), String::new(), "direct".into()),
                Err(err) => {
                    tracing::warn!(target, code = %err.code, "IPPure direct fallback failed");
                    return (None, err.code, String::new());
                }
            }
        }
        (None, last_error, String::new())
    }

    async fn lookup(&self, candidate: &Candidate) -> Lookup {
        let mut lookup = Lookup {
            evidence: Vec::new(),
            risk: None,
            risk_error: String::new(),
            risk_attempted: false,
            query_mode: String::new(),
            country: String::new(),
        };
        if candidate.classification_missing {
            lookup.evidence = self.classification.lookup(&candidate.ip).await;
        }
        if candidate.risk_missing {
            let _guard = self.risk_lock.lock().await;
            let wait = {
                let next = self.risk_next.lock().await;
                next.saturating_duration_since(Instant::now())
            };
            let ready = if wait > Duration::from_secs(10) {
                false
            } else {
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
                before_provider(&self.client, "ippure").await.is_ok()
            };
            if !ready {
                lookup.risk_error = "quota-cooldown".into();
            } else {
                lookup.risk_attempted = true;
                match self.query_risk_via_carrier(&candidate.ip).await {
                    (Some(risk), _, mode) => {
                        *self.risk_next.lock().await = Instant::now() + Duration::from_millis(1500);
                        let next = Utc::now() + chrono::Duration::milliseconds(1500);
                        let _ = after_provider(&self.client, "ippure", next).await;
                        lookup.query_mode = mode;
                        lookup.risk = Some(risk);
                    }
                    (None, code, _) => {
                        *self.risk_next.lock().await = Instant::now() + Duration::from_secs(1800);
                        lookup.risk_error = code;
                        let next = Utc::now() + chrono::Duration::seconds(1800);
                        let _ = after_provider(&self.client, "ippure", next).await;
                    }
                }
            }
        }
        if candidate.country_missing
            && lookup
                .risk
                .as_ref()
                .is_none_or(|risk| risk.country.is_empty())
        {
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
    if let Some(risk) = lookup.risk.as_ref().filter(|risk| risk.ip == candidate.ip) {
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
        value.insert("riskQueryAttemptAt".into(), Value::String(stamp.clone()));
        value.insert("riskQueryStatus".into(), Value::String("success".into()));
        value.insert("riskQueryError".into(), Value::String(String::new()));
        value.insert("queryMode".into(), Value::String(lookup.query_mode.clone()));
        if lookup.evidence.iter().all(|e| e.provider != "ippure") {
            lookup.evidence.push(ipcheck::ippure_evidence(
                &candidate.ip,
                &risk.attributes,
                &stamp,
            ));
        }
    } else if lookup.risk_attempted && lookup.risk.is_none() {
        // A real IPPure request for this IP failed. Record it so the row is not
        // treated as "never attempted" after a restart or provider recovery.
        value.insert("riskQueryAttemptAt".into(), Value::String(stamp.clone()));
        value.insert("riskQueryStatus".into(), Value::String("error".into()));
        value.insert(
            "riskQueryError".into(),
            Value::String(lookup.risk_error.clone()),
        );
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
    if candidate.classification_missing {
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
    let client = pool
        .settings()
        .dedicated("node-attributes-client")
        .await?;
    let saver = pool
        .settings()
        .dedicated("node-attributes-saver")
        .await?;
    let cfg = Config::from_env();
    let shared = Arc::new(Shared {
        enricher: Enricher {
            classification: ipcheck::Client::from_env(),
            risk: Arc::new(IppureClient::from_env()),
            client,
            risk_lock: Mutex::new(()),
            geo_lock: Mutex::new(()),
            risk_next: Mutex::new(Instant::now()),
            geo_next: Mutex::new(Instant::now()),
        },
        saver: Mutex::new(saver),
        failed: Mutex::new(HashMap::new()),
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
        let now = Instant::now();
        let mut failed = shared.failed.lock().await;
        failed.retain(|_, until| now < *until);
        let limit = (cfg.workers * 2 + failed.len()) as i64;
        drop(failed);
        let candidates = match due(
            &owner,
            limit,
            !provider_waiting(&owner, "ippure").await.unwrap_or(false),
        )
        .await
        {
            Ok(candidates) => candidates,
            Err(err) => {
                tracing::error!(error = %err, "attributes due failed");
                continue;
            }
        };
        let mut active: HashSet<String> = HashSet::new();
        for candidate in candidates {
            {
                let failed = shared.failed.lock().await;
                if active.contains(&candidate.ip)
                    || failed.get(&candidate.ip).is_some_and(|until| now < *until)
                {
                    continue;
                }
            }
            let Ok(permit) = shared.semaphore.clone().try_acquire_owned() else {
                break;
            };
            active.insert(candidate.ip.clone());
            let state = shared.clone();
            tokio::spawn(async move {
                if !current(&state.enricher.client, &candidate.ip)
                    .await
                    .unwrap_or(false)
                {
                    return;
                }
                let lookup = state.enricher.lookup(&candidate).await;
                let data = has_data(&lookup, &candidate.ip);
                let deferred = risk_deferred(&candidate, &lookup);
                if !data && !lookup.risk_attempted {
                    // Risk was deferred by the global provider cooldown rather
                    // than tried for this IP. Do not consume its retry slot for
                    // six hours; only back off briefly while other components
                    // are still missing.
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
    semaphore: Arc<Semaphore>,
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
            country: String::new(),
        }
    }

    #[test]
    fn failed_risk_attempt_is_recorded_without_losing_placeholder() {
        let candidate = candidate();
        let mut lookup = lookup(true, "upstream-refused");
        assert!(risk_failed(&candidate, &lookup));
        assert!(!risk_deferred(&candidate, &lookup));
        let value = merge(&candidate, &mut lookup, Utc::now());
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], "IP 风险属性待查询");
        assert_eq!(value["country"], "US");
        assert_eq!(value["riskQueryStatus"], "error");
        assert_eq!(value["riskQueryError"], "upstream-refused");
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
    }
}
