//! Exit-IP enrichment: classification vote, IPPure risk and country fallback.
//!
//! Enrichment never probes nodes and never touches availability. It requires a
//! current verified exit observation for the same incarnation.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::collector::{IppureClient, IppureResult};
use crate::ipcheck::{self, Evidence};
use crate::store::{PgPool, PgSettings};

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS node_explorer_ip_attributes(ip text PRIMARY KEY,checked_at timestamptz NOT NULL,payload jsonb NOT NULL);
CREATE TABLE IF NOT EXISTS node_explorer_attribute_attempts(ip text PRIMARY KEY,next_at timestamptz NOT NULL);
DO $$ BEGIN
 IF EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='node_explorer_attribute_attempts'::regclass AND attname='checked_at' AND NOT attisdropped) THEN
  ALTER TABLE node_explorer_attribute_attempts ALTER COLUMN checked_at DROP NOT NULL;
 END IF;
END $$;
CREATE INDEX IF NOT EXISTS node_explorer_attribute_due ON node_explorer_attribute_attempts(next_at,ip);
CREATE TABLE IF NOT EXISTS node_explorer_attribute_limits(provider text PRIMARY KEY,next_at timestamptz NOT NULL);
"#;

const ELIGIBLE: &str = r#"n.available
 AND (NOT n.source_managed OR EXISTS (SELECT 1 FROM node_explorer_active_source_members m WHERE m.identity=n.identity))
 AND e.ip<>'' AND e.payload->>'verified'='true' AND coalesce(e.payload->>'error','')=''
 AND e.payload->>'incarnation'=n.incarnation AND e.payload->>'configDigest'=n.digest
 AND e.payload->>'ip'=e.ip AND e.checked_at>now()-interval '6 hours'
 AND pg_input_is_valid(e.ip,'inet') AND e.ip !~ '/' AND e.ip !~ '%'
 AND e.ip=host(CASE WHEN pg_input_is_valid(e.ip,'inet') THEN e.ip::inet END)
 AND NOT (CASE WHEN pg_input_is_valid(e.ip,'inet') THEN e.ip::inet END <<= ANY(ARRAY[
 '0.0.0.0/8','10.0.0.0/8','100.64.0.0/10','127.0.0.0/8','169.254.0.0/16','172.16.0.0/12','192.168.0.0/16','192.0.0.0/24','192.0.2.0/24','198.18.0.0/15','198.51.100.0/24','203.0.113.0/24','224.0.0.0/3','::/128','::1/128','::ffff:0:0/96','fc00::/7','fe80::/10','ff00::/8','2001:db8::/32']::inet[]))"#;

// Attempt scheduling is durable, including negative results. The time of
// each successful dimension is separate, so retrying one does not refresh others.
fn due_sql() -> String {
    format!(
        r#"SELECT e.ip,coalesce(a.payload,'{{}}'::jsonb),
 (coalesce(a.payload->'classification'->>'version','')<>'9' OR coalesce(a.payload->'classification'->>'checkedAt','') < to_char(now() AT TIME ZONE 'UTC'-interval '24 hours','YYYY-MM-DD"T"HH24:MI:SS')
  OR NOT coalesce(jsonb_typeof(a.payload->'classification'->'types')='array' AND a.payload->'classification'->'types'<>'[]'::jsonb,false)),
 (position(':' in e.ip)=0 AND
  (coalesce(a.payload->>'status','')<>'success' OR coalesce(a.payload->>'riskQueryCheckedAt',a.payload->>'checkedAt','') < to_char(now() AT TIME ZONE 'UTC'-interval '7 days','YYYY-MM-DD"T"HH24:MI:SS'))),
 (coalesce(a.payload->>'country','')='' OR coalesce(a.payload->>'countryCheckedAt','') < to_char(now() AT TIME ZONE 'UTC'-interval '7 days','YYYY-MM-DD"T"HH24:MI:SS'))
 FROM (SELECT DISTINCT e.ip FROM node_explorer_exits e JOIN node_explorer_node_registry n USING(identity) WHERE {ELIGIBLE}) e
 LEFT JOIN node_explorer_ip_attributes a ON a.ip=e.ip AND a.payload->>'ip'=e.ip
 LEFT JOIN node_explorer_attribute_attempts t ON t.ip=e.ip
 WHERE NOT (e.ip=ANY($2::text[])) AND (t.ip IS NULL OR t.next_at<=now())
 ORDER BY coalesce(t.next_at,'1970-01-01'::timestamptz),e.ip LIMIT $1"#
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
    client
        .batch_execute(SCHEMA_SQL)
        .await
        .map_err(|err| format!("schema: {err}"))?;
    Ok(client)
}

async fn due(
    client: &tokio_postgres::Client,
    limit: i64,
    active: &[String],
) -> Result<Vec<Candidate>, String> {
    let rows = client
        .query(&due_sql(), &[&limit, &active])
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

#[derive(Clone)]
struct Lookup {
    evidence: Vec<Evidence>,
    risk: Option<IppureResult>,
    risk_error: String,
    risk_attempted: bool,
    country: String,
    country_provider: String,
    country_conflict: bool,
}

fn has_data(lookup: &Lookup, ip: &str) -> bool {
    if lookup.country_conflict {
        return true;
    }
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
    async fn lookup(&self, candidate: &Candidate) -> Lookup {
        let mut lookup = Lookup {
            evidence: Vec::new(),
            risk: None,
            risk_error: String::new(),
            risk_attempted: false,
            country: String::new(),
            country_provider: String::new(),
            country_conflict: false,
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
                match self.risk.query(&candidate.ip).await {
                    Ok(risk) => {
                        *self.risk_next.lock().await = Instant::now() + Duration::from_millis(1500);
                        let next = Utc::now() + chrono::Duration::milliseconds(1500);
                        let _ = after_provider(&self.client, "ippure", next).await;
                        lookup.risk = Some(risk);
                    }
                    Err(err) => {
                        *self.risk_next.lock().await = Instant::now() + Duration::from_secs(1800);
                        lookup.risk_error = err.code;
                        let next = Utc::now() + chrono::Duration::seconds(1800);
                        let _ = after_provider(&self.client, "ippure", next).await;
                    }
                }
            }
        }
        if candidate.country_missing {
            match country_evidence(&candidate.ip, &lookup.evidence, lookup.risk.as_ref()) {
                Ok(Some((country, provider))) => {
                    lookup.country = country;
                    lookup.country_provider = provider;
                }
                Ok(None) => {}
                Err(()) => lookup.country_conflict = true,
            }
        }
        if candidate.country_missing && lookup.country.is_empty() && !lookup.country_conflict {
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
                        lookup.country_provider = "geolocation".into();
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

fn country_evidence(
    ip: &str,
    evidence: &[Evidence],
    risk: Option<&IppureResult>,
) -> Result<Option<(String, String)>, ()> {
    let mut countries: Vec<_> = evidence
        .iter()
        .filter(|e| e.ip == ip && e.query_status == "success" && e.country.len() == 2)
        .map(|e| (e.country.as_str(), e.provider.as_str()))
        .collect();
    if let Some(risk) = risk.filter(|r| r.ip == ip && r.country.len() == 2) {
        countries.push((risk.country.as_str(), "ippure"));
    }
    let Some((country, provider)) = countries.first() else {
        return Ok(None);
    };
    if countries.iter().all(|(code, _)| code == country) {
        Ok(Some((country.to_string(), provider.to_string())))
    } else {
        Err(())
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
        value.remove("source");
        value.remove("sourceEvidence");
        if !risk.source.is_empty() {
            value.insert("source".into(), Value::String(risk.source.clone()));
            value.insert("sourceEvidence".into(), json!("explicit-provider"));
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
        value.insert("queryMode".into(), Value::String("direct".into()));
        if lookup.evidence.iter().all(|e| e.provider != "ippure") {
            lookup.evidence.push(ipcheck::ippure_evidence(
                &candidate.ip,
                &risk.attributes,
                &stamp,
            ));
        }
    }
    if candidate.risk_missing && lookup.risk.is_none() && !lookup.risk_error.is_empty() {
        value.insert("riskQueryStatus".into(), json!("error"));
        value.insert("riskQueryError".into(), json!(lookup.risk_error));
        if lookup.risk_attempted {
            value.insert("riskQueryAttemptAt".into(), json!(stamp));
        }
    }
    if candidate.country_missing {
        if lookup.country_conflict {
            value.remove("country");
            value.insert("countryEvidence".into(), json!("conflict"));
        } else if lookup.country.len() == 2 {
            value.insert("country".into(), json!(lookup.country));
            value.insert("countryEvidence".into(), json!(lookup.country_provider));
            value.insert("countryCheckedAt".into(), json!(stamp));
        }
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
    let now = Utc::now();
    if has_data(lookup, &candidate.ip) {
        let previous: Option<Value> = tx
            .query_opt(
                "SELECT payload FROM node_explorer_ip_attributes WHERE ip=$1 FOR UPDATE",
                &[&candidate.ip],
            )
            .await
            .map_err(|err| format!("previous attributes: {err}"))?
            .map(|row| row.get(0));
        let mut candidate = candidate.clone();
        candidate.previous = previous
            .filter(|v| v.get("ip").and_then(Value::as_str) == Some(&candidate.ip))
            .unwrap_or_else(|| Value::Object(Map::new()));
        let value = merge(&candidate, &mut lookup.clone(), now);
        tx.execute(
            "INSERT INTO node_explorer_ip_attributes(ip,checked_at,payload) VALUES($1,$2,$3) ON CONFLICT(ip) DO UPDATE SET checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload WHERE node_explorer_ip_attributes.payload IS DISTINCT FROM EXCLUDED.payload",
            &[&candidate.ip, &now, &value],
        )
        .await
        .map_err(|err| format!("attributes upsert: {err}"))?;
    }
    let class_resolved = !candidate.classification_missing
        || !ipcheck::score(&candidate.ip, &lookup.evidence, now)
            .types
            .is_empty();
    let risk_resolved = !candidate.risk_missing || lookup.risk.is_some();
    let country_resolved = !candidate.country_missing || lookup.country.len() == 2;
    let next = if class_resolved && risk_resolved && country_resolved {
        now + chrono::Duration::hours(24)
    } else {
        now + chrono::Duration::from_std(retry).unwrap_or_else(|_| chrono::Duration::hours(1))
    };
    tx.execute(
        "INSERT INTO node_explorer_attribute_attempts(ip,next_at) VALUES($1,$2) ON CONFLICT(ip) DO UPDATE SET next_at=EXCLUDED.next_at",
        &[&candidate.ip, &next],
    )
    .await
    .map_err(|err| format!("attempt upsert: {err}"))?;
    tx.commit().await.map_err(|err| format!("commit: {err}"))?;
    Ok(())
}

pub async fn heartbeat(
    client: &tokio_postgres::Client,
    running: bool,
    classification: &ipcheck::Client,
) -> Result<(), String> {
    client
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('exit-attributes',now(),$1) ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=EXCLUDED.payload",
            &[&json!({
                "running": running,
                "error": "",
                "peakRssMb": crate::runtime::peak_rss_mb(),
                "providerHosts": classification.host_counts().await,
            })],
        )
        .await
        .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

pub async fn run() -> Result<(), String> {
    let classification = ipcheck::Client::from_env()?;
    let cfg = Config::from_env();
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    crate::store::ensure_schema(&pool).await?;
    let owner = acquire(&pool).await?;
    let client = pool.settings().dedicated("node-attributes-client").await?;
    let mut saver = pool.settings().dedicated("node-attributes-saver").await?;
    let enricher = Enricher {
        classification,
        risk: Arc::new(IppureClient::from_env()),
        client,
        risk_lock: Mutex::new(()),
        geo_lock: Mutex::new(()),
        risk_next: Mutex::new(Instant::now()),
        geo_next: Mutex::new(Instant::now()),
    };
    heartbeat(&owner, true, &enricher.classification).await?;
    let mut beats = tokio::time::interval(Duration::from_secs(15));
    beats.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ticks = tokio::time::interval(cfg.poll);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut active = HashSet::<String>::new();
    let mut work = FuturesUnordered::new();
    let mut next_scan = Instant::now();
    loop {
        tokio::select! {
            _ = beats.tick() => heartbeat(&owner,true,&enricher.classification).await?,
            done = work.next(), if !work.is_empty() => {
                if let Some((candidate, lookup)) = done {
                    if let Err(err) = save(&mut saver, &candidate, &lookup, cfg.retry).await {
                        tracing::warn!(error=%err, "attributes save failed");
                        next_scan = Instant::now() + Duration::from_secs(15);
                    }
                    active.remove(&candidate.ip);
                }
            }
            _ = ticks.tick(), if active.len() < cfg.workers => {
                if Instant::now() < next_scan { continue; }
                let excluded: Vec<String> = active.iter().cloned().collect();
                let candidates = match due(&owner, (cfg.workers-active.len()) as i64, &excluded).await {
                    Ok(candidates) => candidates,
                    Err(err) => {
                        tracing::warn!(error=%err, "attributes due failed");
                        next_scan = Instant::now() + Duration::from_secs(15);
                        continue;
                    }
                };
                if candidates.is_empty() {
                    next_scan = Instant::now() + Duration::from_secs(15);
                }
                for candidate in candidates {
                    if !active.insert(candidate.ip.clone()) { continue; }
                    let refresher = &enricher;
                    work.push(async move {
                        let lookup = tokio::time::timeout(cfg.timeout, refresher.lookup(&candidate))
                            .await.unwrap_or_else(|_| Lookup {
                                evidence: Vec::new(), risk: None, country: String::new(),
                                country_provider: String::new(), country_conflict: false,
                                risk_error: "timeout".into(), risk_attempted: true,
                            });
                        (candidate,lookup)
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample(ip: &str, provider: &str, country: &str) -> Evidence {
        Evidence {
            ip: ip.into(),
            provider: provider.into(),
            country: country.into(),
            asn: "AS64496".into(),
            query_status: "success".into(),
            ..Default::default()
        }
    }
    #[test]
    fn geography_is_by_ip_not_by_asn_and_conflicts_abstain() {
        let v4 = "203.0.113.7";
        let v6 = "2001:db8::7";
        let mut data = vec![
            sample(v4, "a", "JP"),
            sample(v6, "a", "US"),
            sample(v4, "b", "JP"),
        ];
        assert_eq!(
            country_evidence(v4, &data, None),
            Ok(Some(("JP".into(), "a".into())))
        );
        assert_eq!(
            country_evidence(v6, &data, None),
            Ok(Some(("US".into(), "a".into())))
        );
        data.push(sample(v4, "c", "US"));
        assert_eq!(country_evidence(v4, &data, None), Err(()));
        assert_eq!(country_evidence("203.0.113.8", &data, None), Ok(None));
    }
}
