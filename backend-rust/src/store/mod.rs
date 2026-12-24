//! PostgreSQL access shared by the API and the probe services.
//!
//! A deliberately small pool: the API is the only process issuing interactive
//! queries, and the probe services use one writer connection. `PGPOOL_MAX`
//! keeps the total connections bounded (the PHP API used 8 *per worker*,
//! which is where the 40+ peak came from).

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio_postgres::{Client, IsolationLevel, NoTls};

use crate::api::country;
use crate::api::presenter::num_value;

#[derive(Clone, Debug)]
pub struct PgSettings {
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub password: String,
    pub schema: String,
    pub max_connections: usize,
    pub statement_timeout_ms: u64,
}

impl PgSettings {
    pub fn from_env() -> Self {
        let max = crate::config::var("PGPOOL_MAX")
            .and_then(|v| v.parse().ok())
            .unwrap_or(8usize)
            .clamp(1, 64);
        PgSettings {
            host: crate::config::env("PGHOST", "127.0.0.1"),
            port: crate::config::var("PGPORT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(5432),
            database: crate::config::env("PGDATABASE", "node_explorer"),
            user: crate::config::env("PGUSER", ""),
            password: crate::config::env("PGPASSWORD", ""),
            schema: crate::config::env("PGSCHEMA", "public"),
            max_connections: max,
            statement_timeout_ms: crate::config::var("PG_STATEMENT_TIMEOUT_MS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(10_000),
        }
    }

    fn config(&self) -> tokio_postgres::Config {
        let mut cfg = tokio_postgres::Config::new();
        cfg.host(&self.host)
            .port(self.port)
            .dbname(&self.database)
            .user(&self.user)
            .password(&self.password)
            .application_name("node-explorer-rust")
            .connect_timeout(Duration::from_secs(10));
        cfg
    }

    /// Opens a dedicated (non-pooled) session, used by services that must hold
    /// an advisory lock for their whole lifetime.
    pub async fn dedicated(&self, application: &str) -> Result<Client, String> {
        let mut cfg = self.config();
        cfg.application_name(application);
        let (client, connection) = cfg
            .connect(NoTls)
            .await
            .map_err(|err| format!("pg connect: {err}"))?;
        tokio::spawn(async move {
            if let Err(err) = connection.await {
                tracing::warn!(error = %err, "pg dedicated connection closed");
            }
        });
        if !is_safe_identifier(&self.schema) {
            return Err("invalid PGSCHEMA".into());
        }
        client
            .batch_execute(&format!(
                "SET search_path TO \"{}\"; SET statement_timeout = {}",
                self.schema, self.statement_timeout_ms
            ))
            .await
            .map_err(|err| format!("pg setup: {err}"))?;
        Ok(client)
    }
}

pub struct PgPool {
    inner: Arc<PoolInner>,
    settings: PgSettings,
    wait_ms: AtomicU64,
}

struct PoolInner {
    idle: Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
}

pub struct PooledConn {
    client: Option<Client>,
    inner: Arc<PoolInner>,
}

impl Deref for PooledConn {
    type Target = Client;
    fn deref(&self) -> &Client {
        self.client.as_ref().expect("pooled connection")
    }
}

impl DerefMut for PooledConn {
    fn deref_mut(&mut self) -> &mut Client {
        self.client.as_mut().expect("pooled connection")
    }
}

impl Drop for PooledConn {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            // A closed/broken connection must not be reused.
            if !client.is_closed() {
                if let Ok(mut idle) = self.inner.idle.lock() {
                    if idle.len() < 64 {
                        idle.push(client);
                    }
                }
            }
        }
        self.inner.permits.add_permits(1);
    }
}

impl PgPool {
    /// Constructs the pool without touching the network. The API must boot
    /// (and serve `/api/health`) even when PostgreSQL is restarting; data
    /// endpoints then return 503 until a connection succeeds.
    pub async fn connect(settings: PgSettings) -> Result<Arc<PgPool>, String> {
        if !is_safe_identifier(&settings.schema) {
            return Err("invalid PGSCHEMA".into());
        }
        Ok(Arc::new(PgPool {
            inner: Arc::new(PoolInner {
                idle: Mutex::new(Vec::new()),
                permits: Arc::new(Semaphore::new(settings.max_connections)),
            }),
            settings,
            wait_ms: AtomicU64::new(0),
        }))
    }

    async fn open(&self) -> Result<Client, String> {
        let (client, connection) = self
            .settings
            .config()
            .connect(NoTls)
            .await
            .map_err(|err| format!("pg connect: {err}"))?;
        tokio::spawn(async move {
            if let Err(err) = connection.await {
                tracing::warn!(error = %err, "pg connection closed");
            }
        });
        if !is_safe_identifier(&self.settings.schema) {
            client
                .simple_query("SELECT 1")
                .await
                .map_err(|err| format!("pg setup: {err}"))?;
            return Err("invalid PGSCHEMA".into());
        }
        client
            .batch_execute(&format!(
                "SET search_path TO \"{}\"; SET statement_timeout = {}",
                self.settings.schema, self.settings.statement_timeout_ms
            ))
            .await
            .map_err(|err| format!("pg setup: {err}"))?;
        Ok(client)
    }

    pub async fn get(&self) -> Result<PooledConn, String> {
        let started = Instant::now();
        let permit = self
            .inner
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "pg pool closed".to_string())?;
        self.wait_ms
            .store(started.elapsed().as_millis() as u64, Ordering::Relaxed);
        let reused = {
            let mut idle = self.inner.idle.lock().map_err(|_| "pg pool poisoned")?;
            idle.pop()
        };
        let client = match reused {
            Some(client) if !client.is_closed() => client,
            _ => self.open().await?,
        };
        // The guard owns one permit and returns it on drop.
        permit.forget();
        Ok(PooledConn {
            client: Some(client),
            inner: self.inner.clone(),
        })
    }

    pub fn settings(&self) -> &PgSettings {
        &self.settings
    }

    /// Last time a caller had to wait for a pool permit, in milliseconds.
    pub fn wait_ms(&self) -> u64 {
        self.wait_ms.load(Ordering::Relaxed)
    }

    /// Cross-process slot for memory-heavy work (one probe batch, one exit
    /// batch, or one Node conversion). The returned session owns the
    /// PostgreSQL advisory lock; dropping it releases the slot even if the
    /// process is killed.
    pub async fn acquire_heavy(&self, application: &str) -> Result<Option<Client>, String> {
        let client = self.settings.dedicated(application).await?;
        let locked: bool = client
            .query_one(
                "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-explorer-heavy-task'))",
                &[],
            )
            .await
            .map_err(|err| format!("heavy lock: {err}"))?
            .get(0);
        Ok(if locked { Some(client) } else { None })
    }

    pub async fn ping(&self) -> Result<(), String> {
        let conn = self.get().await?;
        conn.simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(|err| format!("pg ping: {err}"))
    }
}

fn is_safe_identifier(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

const FACTS_SQL: &str = r#"
SELECT identity, coalesce(country,'unknown') AS country, coalesce(ip_status,'error') AS ip_status,
  (coalesce(nullif(btrim(node->>'rawLink'),''),btrim(node->>'generatedLink'),'')<>'')::text AS has_original_link,
  coalesce(nullif(country,''),'unknown') AS region,
  node->>'name' AS name,
  node->>'baseName' AS base_name,
  node->>'server' AS server,
  node->>'sni' AS sni,
  node->>'type' AS node_type,
  coalesce(nullif(node->>'type',''),'unknown') AS protocol,
  coalesce(nullif(node->>'network',''),'unknown') AS network,
  coalesce((node->>'speed')::double precision,0)::text AS speed,
  coalesce((node->>'tls')::boolean,false)::text AS tls,
  coalesce((node->>'reality')::boolean,false)::text AS reality,
  coalesce((node->>'udp')::boolean,false)::text AS udp,
  (node->>'speedTest')::boolean::text AS speed_test,
  (node->>'mediaCheck')::boolean::text AS media_check,
  attributes->>'ip' AS attributes_ip,
  attributes->>'source' AS ip_source,
  attributes->>'asnOrganization' AS asn_organization,
  (attributes->>'score')::double precision::text AS ip_score,
  (attributes->>'humanPercent')::double precision::text AS human_percent,
  coalesce(attributes->'classification','null'::jsonb) AS classification,
  CASE WHEN jsonb_typeof(attributes->'attributes') = 'array' THEN attributes->'attributes' ELSE '[]'::jsonb END AS ip_attributes,
  coalesce((connectivity->>'reachable')::boolean,false)::text AS reachable,
  connectivity->>'error' AS connectivity_error,
  connectivity->>'checkedAt' AS connectivity_at,
  exit_payload->>'ip' AS reported_exit_ip,
  exit_payload->>'error' AS exit_error,
  exit_payload->>'checkedAt' AS exit_at,
  to_jsonb(ARRAY(SELECT DISTINCT coalesce(nullif(m->>'platform',''),nullif(m->>'Platform',''),nullif(m->>'tag',''),m->>'Tag') FROM jsonb_array_elements(coalesce(nullif(node->'media','null'::jsonb),'[]'::jsonb)) m WHERE coalesce(nullif(m->>'tag',''),nullif(m->>'Tag',''),nullif(m->>'platform',''),m->>'Platform','')<>'')) AS media,
  coalesce(source,'unknown') AS source
FROM node_explorer_live_facts
"#;

pub async fn load_facts(conn: &Client) -> Result<Vec<crate::api::results::Row>, String> {
    let rows = conn
        .query(FACTS_SQL, &[])
        .await
        .map_err(|err| format!("facts query: {err}"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(crate::api::results::row_from_columns(
            crate::api::results::FactColumns {
                identity: row.get(0),
                country: row.get(1),
                ip_status: row.get(2),
                has_original_link: row.get(3),
                region: row.get(4),
                name: row.get(5),
                base_name: row.get(6),
                server: row.get(7),
                sni: row.get(8),
                node_type: row.get(9),
                protocol: row.get(10),
                network: row.get(11),
                speed: row.get(12),
                tls: row.get(13),
                reality: row.get(14),
                udp: row.get(15),
                speed_test: row.get(16),
                media_check: row.get(17),
                attributes_ip: row.get(18),
                ip_source: row.get(19),
                asn_organization: row.get(20),
                ip_score: row.get(21),
                human_percent: row.get(22),
                classification: row.get(23),
                ip_attributes: row.get(24),
                reachable: row.get(25),
                connectivity_error: row.get(26),
                connectivity_at: row.get(27),
                reported_exit_ip: row.get(28),
                exit_error: row.get(29),
                exit_at: row.get(30),
                media: row.get(31),
                source: row.get(32),
            },
        ));
    }
    Ok(out)
}

pub async fn load_payloads_for(
    pool: &Arc<PgPool>,
    identities: &[String],
) -> Result<std::collections::HashMap<String, Value>, String> {
    if identities.is_empty() {
        return Ok(Default::default());
    }
    let conn = pool.get().await?;
    load_payloads(&conn, identities).await
}

pub async fn load_payloads(
    conn: &Client,
    identities: &[String],
) -> Result<std::collections::HashMap<String, Value>, String> {
    if identities.is_empty() {
        return Ok(Default::default());
    }
    let rows = conn
        .query(
            "SELECT identity, payload FROM node_explorer_live_nodes WHERE identity = ANY($1::text[])",
            &[&identities],
        )
        .await
        .map_err(|err| format!("payload query: {err}"))?;
    let mut map = std::collections::HashMap::new();
    for row in rows {
        map.insert(row.get::<_, String>(0), row.get::<_, Value>(1));
    }
    Ok(map)
}

/// Reads facts and payloads in one repeatable-read snapshot, like the PHP API.
/// The callback picks which identities are needed for the current page.
pub async fn load_results_snapshot<F>(
    pool: &PgPool,
    identities_for: F,
) -> Result<
    (
        Vec<crate::api::results::Row>,
        std::collections::HashMap<String, Value>,
    ),
    String,
>
where
    F: FnOnce(&[crate::api::results::Row]) -> Vec<String>,
{
    let conn = pool.get().await?;
    conn.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(|err| format!("pg begin: {err}"))?;
    let facts = load_facts(&conn).await;
    let result = match facts {
        Ok(rows) => {
            let identities = identities_for(&rows);
            let payloads = load_payloads(&conn, &identities).await;
            match payloads {
                Ok(payloads) => Ok((rows, payloads)),
                Err(err) => Err(err),
            }
        }
        Err(err) => Err(err),
    };
    let _ = conn.batch_execute("COMMIT").await;
    result
}

/// The visibility gate: one node counts once, in the same order as the view.
const VISIBILITY_SQL: &str = r#"
SELECT reason, count(*) AS total FROM (
 SELECT CASE
 WHEN NOT n.available THEN 'unavailable'
 WHEN c.checked_at IS NULL OR c.checked_at<=now()-interval '6 hours' THEN 'expired'
 WHEN c.payload->>'reachable' IS DISTINCT FROM 'true'
   OR c.payload->>'incarnation' IS DISTINCT FROM n.incarnation
   OR c.payload->>'configDigest' IS DISTINCT FROM n.digest THEN 'unverified'
 WHEN e.payload->>'verified' IS DISTINCT FROM 'true' OR e.checked_at<=now()-interval '6 hours' THEN 'unverifiedExit'
 ELSE 'published' END AS reason
 FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_connectivity c USING(identity)
 LEFT JOIN node_explorer_exits e USING(identity)
) states GROUP BY reason
"#;

pub struct ServiceMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

pub const SERVICES: &[ServiceMeta] = &[
    ServiceMeta {
        id: "api",
        name: "节点 API",
        description: "提供节点列表与监控接口",
    },
    ServiceMeta {
        id: "source-ingest",
        name: "数据采集",
        description: "导入订阅与 Qilan 节点",
    },
    ServiceMeta {
        id: "exit-provision",
        name: "出口检测",
        description: "核验节点实际出口 IP",
    },
    ServiceMeta {
        id: "exit-attributes",
        name: "IP 属性",
        description: "更新 IP 分类与风险信息",
    },
    ServiceMeta {
        id: "node-liveness",
        name: "节点测活",
        description: "独立使用 Xray / Mihomo 更新节点可用状态",
    },
];

fn php_non_empty(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(Value::String(s)) => !s.is_empty() && s != "0",
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(_)) => true,
    }
}

fn iso(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

pub async fn load_services(pool: &Arc<PgPool>) -> Result<Value, String> {
    let conn = pool.get().await?;
    let now: i64 = conn
        .query_one("SELECT extract(epoch FROM now())::bigint", &[])
        .await
        .map_err(|err| format!("now: {err}"))?
        .get(0);
    let rows = conn
        .query(
            "SELECT service, updated_at, payload FROM node_explorer_service_status",
            &[],
        )
        .await
        .map_err(|err| format!("services query: {err}"))?;
    let mut status: std::collections::HashMap<String, (DateTime<Utc>, Value)> = Default::default();
    for row in rows {
        status.insert(row.get(0), (row.get(1), row.get(2)));
    }

    let mut services = Vec::new();
    for meta in SERVICES {
        let (status_text, message, updated_at) = match status.get(meta.id) {
            None => ("unknown", "尚未收到服务心跳", Value::Null),
            Some((updated, payload)) => {
                let age = now - updated.timestamp();
                if age > 90 {
                    (
                        "stale",
                        "超过 90 秒未收到心跳",
                        Value::String(iso(*updated)),
                    )
                } else {
                    let degraded = payload.get("running") != Some(&Value::Bool(true))
                        || php_non_empty(payload.get("error"))
                        || php_non_empty(payload.get("sourceWarning"));
                    if degraded {
                        (
                            "degraded",
                            "服务报告异常或正在准备，请检查运行日志",
                            Value::String(iso(*updated)),
                        )
                    } else {
                        ("healthy", "心跳正常", Value::String(iso(*updated)))
                    }
                }
            }
        };
        services.push(json!({
            "id": meta.id,
            "name": meta.name,
            "description": meta.description,
            "status": status_text,
            "updatedAt": updated_at,
            "message": message,
        }));
    }

    let liveness_payload = status
        .get("node-liveness")
        .map(|(_, payload)| payload.clone())
        .unwrap_or_else(|| Value::Object(Map::new()));
    let mut safe = Map::new();
    for key in [
        "xrayQueued",
        "mihomoQueued",
        "inFlight",
        "lastDurationSeconds",
        "peakRssMb",
        "kernelStarts",
        "kernelFailures",
        "pgWaitMs",
    ] {
        let value = liveness_payload.get(key).and_then(Value::as_i64);
        safe.insert(
            key.into(),
            match value {
                Some(value) => json!(value.max(0)),
                None => Value::Null,
            },
        );
    }
    for key in ["lastCompletedAt", "cycleStartedAt"] {
        let stamp = liveness_payload
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("");
        let parsed = if stamp.is_empty() || stamp.starts_with("0001-") {
            Value::Null
        } else {
            match DateTime::parse_from_rfc3339(stamp) {
                Ok(dt) => Value::String(iso(dt.with_timezone(&Utc))),
                Err(_) => Value::Null,
            }
        };
        safe.insert(key.into(), parsed);
    }
    let mut results = Map::new();
    for key in ["reachable", "unreachable", "config_error", "infrastructure"] {
        results.insert(key.into(), json!(0));
    }
    if let Some(counts) = liveness_payload.get("counts").and_then(Value::as_object) {
        for (key, count) in counts {
            let status_key = key.split_once(':').map(|(_, v)| v).unwrap_or("");
            if let Some(slot) = results.get_mut(status_key) {
                *slot = json!(count.as_i64().unwrap_or(0).max(0));
            }
        }
    }
    safe.insert("results".into(), Value::Object(results));

    let mut visibility = Map::new();
    for key in [
        "published",
        "unavailable",
        "expired",
        "unverified",
        "unverifiedExit",
    ] {
        visibility.insert(key.into(), json!(0));
    }
    let rows = conn
        .query(VISIBILITY_SQL, &[])
        .await
        .map_err(|err| format!("visibility query: {err}"))?;
    for row in rows {
        let reason: String = row.get(0);
        let total: i64 = row.get(1);
        if let Some(slot) = visibility.get_mut(&reason) {
            *slot = json!(total);
        }
    }
    safe.insert("visibility".into(), Value::Object(visibility));

    Ok(json!({
        "generatedAt": iso(Utc::now()),
        "services": services,
        "liveness": Value::Object(safe),
    }))
}

const SCHEMA_VERSION: i32 = 2_026_122_501;

/// Serialize schema bootstrap across the five service processes. Without the
/// transaction-scoped advisory lock a fresh PostgreSQL accepts concurrent
/// CREATE/DROP VIEW and index DDL from every container and all but one fail
/// with `db error` before restarting. The version row also avoids replaying
/// the full DDL on every process start once the schema is current.
pub async fn ensure_schema(pool: &Arc<PgPool>) -> Result<(), String> {
    let mut conn = pool.get().await?;
    let tx = conn
        .transaction()
        .await
        .map_err(|err| format!("schema begin: {err}"))?;
    tx.batch_execute(
        "SET LOCAL lock_timeout='30s';
         SET LOCAL statement_timeout='120s';
         SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('node-explorer-schema'));
         CREATE TABLE IF NOT EXISTS node_explorer_service_migrations (
           version integer PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now()
         );",
    )
    .await
    .map_err(|err| format!("schema lock: {err}"))?;
    let applied = tx
        .query_opt(
            "SELECT 1 FROM node_explorer_service_migrations WHERE version=$1",
            &[&SCHEMA_VERSION],
        )
        .await
        .map_err(|err| format!("schema version: {err}"))?
        .is_some();
    if !applied {
        tx.batch_execute(include_str!("../../db/schema.sql"))
            .await
            .map_err(|err| format!("schema: {err}"))?;
        tx.batch_execute(include_str!("../../db/ingestion.sql"))
            .await
            .map_err(|err| format!("ingest schema: {err}"))?;
        tx.execute(
            "INSERT INTO node_explorer_service_migrations(version) VALUES($1) ON CONFLICT DO NOTHING",
            &[&SCHEMA_VERSION],
        )
        .await
        .map_err(|err| format!("schema record: {err}"))?;
    }
    tx.commit()
        .await
        .map_err(|err| format!("schema commit: {err}"))
}

/// `-health` probe used by container health checks.
pub async fn check_health(service: &str) -> bool {
    let Ok(pool) = PgPool::connect(PgSettings::from_env()).await else {
        return false;
    };
    let Ok(conn) = pool.get().await else {
        return false;
    };
    let healthy: Result<bool, _> = conn
        .query_one(
            "SELECT updated_at>now()-interval '90 seconds' AND payload->>'running'='true' AND coalesce(payload->>'error','')='' FROM node_explorer_service_status WHERE service=$1",
            &[&service],
        )
        .await
        .map(|row| row.get::<_, Option<bool>>(0).unwrap_or(false));
    healthy.unwrap_or(false)
}

pub async fn heartbeat(pool: &Arc<PgPool>, service: &str) -> Result<(), String> {
    let conn = pool.get().await?;
    conn.execute(
        "INSERT INTO node_explorer_service_status (service, updated_at, payload) VALUES ($1, now(), $2::jsonb)
         ON CONFLICT (service) DO UPDATE SET updated_at=excluded.updated_at, payload=excluded.payload",
        &[&service, &json!({
            "error": "",
            "running": true,
            "pgWaitMs": pool.wait_ms(),
            "peakRssMb": crate::runtime::peak_rss_mb(),
        })],
    )
    .await
    .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

pub const QILAN_SESSION_SETTING: &str = "qilan.session";

pub async fn load_setting(
    pool: &Arc<PgPool>,
    key: &str,
) -> Result<Option<(String, DateTime<Utc>)>, String> {
    let conn = pool.get().await?;
    let row = conn
        .query_opt(
            "SELECT value, updated_at FROM node_explorer_settings WHERE key=$1",
            &[&key],
        )
        .await
        .map_err(|err| format!("setting read: {err}"))?;
    Ok(row.map(|row| (row.get(0), row.get(1))))
}

pub async fn save_setting(
    pool: &Arc<PgPool>,
    key: &str,
    value: &str,
) -> Result<DateTime<Utc>, String> {
    let conn = pool.get().await?;
    conn.query_one(
        "INSERT INTO node_explorer_settings(key,value,updated_at) VALUES($1,$2,now())
         ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=now()
         RETURNING updated_at",
        &[&key, &value],
    )
    .await
    .map(|row| row.get(0))
    .map_err(|err| format!("setting write: {err}"))
}

pub async fn clear_setting(pool: &Arc<PgPool>, key: &str) -> Result<bool, String> {
    let conn = pool.get().await?;
    conn.execute("DELETE FROM node_explorer_settings WHERE key=$1", &[&key])
        .await
        .map(|count| count > 0)
        .map_err(|err| format!("setting delete: {err}"))
}

pub async fn node_link(pool: &Arc<PgPool>, identity: &str) -> Result<Option<String>, String> {
    let conn = pool.get().await?;
    let rows = conn
        .query(
            "SELECT coalesce(nullif(node->>'rawLink',''),node->>'generatedLink') AS link
             FROM node_explorer_live_facts WHERE identity = $1",
            &[&identity],
        )
        .await
        .map_err(|err| format!("link query: {err}"))?;
    Ok(rows.first().and_then(|row| row.get::<_, Option<String>>(0)))
}

const OPEN_ELIGIBLE: &str = r#"
SELECT f.identity, upper(f.country) AS country, f.node, f.exit_ip,
  CASE WHEN nullif(btrim(f.node->>'rawLink'),'') IS NOT NULL
    THEN f.node->>'rawLink' ELSE f.node->>'generatedLink' END AS link,
  CASE WHEN f.attributes->>'ip'=f.exit_ip
    AND coalesce(f.attributes->>'stale','false')='false'
    THEN f.attributes END AS attributes
FROM node_explorer_live_facts f
WHERE upper(f.country) ~ '^[A-Z]{2}$' AND upper(f.country)<>'ZZ'
  AND coalesce(nullif(btrim(f.node->>'rawLink'),''),nullif(btrim(f.node->>'generatedLink'),'')) IS NOT NULL
"#;

pub async fn open_countries(pool: &Arc<PgPool>) -> Result<Value, String> {
    let conn = pool.get().await?;
    let sql = format!(
        "WITH eligible AS ({OPEN_ELIGIBLE})
         SELECT country, count(*) AS total FROM eligible GROUP BY country ORDER BY country COLLATE \"C\""
    );
    let rows = conn
        .query(&sql, &[])
        .await
        .map_err(|err| format!("open countries: {err}"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let code: String = row.get(0);
        let total: i64 = row.get(1);
        out.push(json!({
            "code": code,
            "name": country::name(&code),
            "node_count": total,
        }));
    }
    Ok(Value::Array(out))
}

const OPEN_STANDARD: &str = r#"
prepared AS (
  SELECT e.*,
    CASE WHEN attributes->'classification'->>'ip'=exit_ip
      AND attributes->'classification'->>'version'=$2
      AND jsonb_typeof(attributes->'classification'->'types')='array'
      THEN attributes->'classification'->'types' ELSE '[]'::jsonb END AS types,
    CASE WHEN attributes->>'status'='success' AND jsonb_typeof(attributes->'score')='number'
      THEN (attributes->>'score')::numeric END AS score_value,
    CASE WHEN coalesce(attributes->>'trafficRatioStatus','') IN ('','success')
      AND jsonb_typeof(attributes->'humanPercent')='number'
      THEN (attributes->>'humanPercent')::numeric END AS human_value,
    CASE WHEN coalesce(attributes->>'trafficRatioStatus','') IN ('','success')
      AND jsonb_typeof(attributes->'botPercent')='number'
      THEN (attributes->>'botPercent')::numeric END AS bot_value,
    CASE WHEN attributes->>'status'='success'
      AND attributes->>'source' IN ('原生IP','广播IP') THEN attributes->>'source' END AS ip_source
  FROM eligible e
), ranked AS (
  SELECT p.*,
    CASE WHEN score_value BETWEEN 0 AND 100 THEN score_value END AS risk_score,
    CASE WHEN human_value BETWEEN 0 AND 100 THEN human_value END AS human_percent,
    CASE WHEN bot_value BETWEEN 0 AND 100 THEN bot_value END AS bot_percent,
    c.network_type
  FROM prepared p
  LEFT JOIN LATERAL (
    WITH first_votes AS (
      SELECT DISTINCT ON (coalesce(t.item->>'provider',''))
        coalesce(t.item->>'provider','') AS provider,
        coalesce(nullif(t.item->>'usageType',''),t.item->>'companyType','') AS label
      FROM jsonb_array_elements(p.types) WITH ORDINALITY AS t(item, position)
      ORDER BY coalesce(t.item->>'provider',''), t.position
    ), votes AS (
      SELECT label, count(*) AS total FROM first_votes WHERE label<>'' GROUP BY label
    ), leaders AS (
      SELECT label FROM votes WHERE total=(SELECT max(total) FROM votes)
    )
    SELECT CASE WHEN count(*)=0 THEN NULL
      WHEN count(*)=1 THEN min(label)
      WHEN bool_or(label='住宅IP') THEN '住宅IP'
      WHEN bool_or(label='商业宽带') THEN '商业宽带'
      ELSE '机房IP' END AS network_type FROM leaders
  ) c ON true
)
SELECT identity, node->>'name' AS name, node->>'type' AS type,
  country, exit_ip, link, network_type,
  risk_score::text AS risk_score, human_percent::text AS human_percent,
  bot_percent::text AS bot_percent, ip_source
FROM ranked
ORDER BY
  CASE WHEN network_type='住宅IP' THEN 0
    WHEN network_type IS NOT NULL AND network_type NOT IN ('类型未知','性质未知','性质争议','类型待确认') THEN 1 ELSE 2 END,
  risk_score ASC NULLS LAST,
  CASE WHEN human_percent IS NULL OR bot_percent IS NULL THEN 2
    WHEN human_percent>bot_percent THEN 0 ELSE 1 END,
  CASE ip_source WHEN '原生IP' THEN 0 WHEN '广播IP' THEN 1 ELSE 2 END,
  identity COLLATE "C" ASC
LIMIT $3 OFFSET $4
"#;

pub const OPEN_PAGE_SIZE: i64 = 10;

pub async fn open_nodes(
    pool: &Arc<PgPool>,
    requested_country: &str,
    page: i64,
    voting_version: i64,
) -> Result<Value, String> {
    let country_code = requested_country.to_uppercase();
    let mut conn = pool.get().await?;
    let tx = conn
        .build_transaction()
        .isolation_level(IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await
        .map_err(|err| format!("open nodes begin: {err}"))?;

    let eligible = format!("{OPEN_ELIGIBLE} AND upper(f.country)=$1");
    let total: i64 = tx
        .query_one(
            &format!("SELECT count(*) AS total FROM ({eligible}) eligible"),
            &[&country_code],
        )
        .await
        .map_err(|err| format!("open count: {err}"))?
        .get(0);
    let offset = (page - 1) * OPEN_PAGE_SIZE;
    let mut nodes = Vec::new();
    if offset < total {
        let sql = format!("WITH eligible AS ({eligible}), {OPEN_STANDARD}");
        let rows = tx
            .query(
                &sql,
                &[
                    &country_code,
                    &voting_version.to_string(),
                    &OPEN_PAGE_SIZE,
                    &offset,
                ],
            )
            .await
            .map_err(|err| format!("open nodes: {err}"))?;
        for row in rows {
            nodes.push(present_open_node(&row));
        }
    }
    let has_more = offset + (nodes.len() as i64) < total;
    tx.commit()
        .await
        .map_err(|err| format!("open commit: {err}"))?;

    Ok(json!({
        "country": country_code,
        "mode": "standard",
        "page": page,
        "page_size": OPEN_PAGE_SIZE,
        "total": total,
        "has_more": has_more,
        "nodes": nodes,
    }))
}

fn present_open_node(row: &tokio_postgres::Row) -> Value {
    const NOISE: [&str; 4] = ["类型未知", "性质未知", "性质争议", "类型待确认"];
    let identity: String = row.get(0);
    let name: Option<String> = row.get(1);
    let node_type: Option<String> = row.get(2);
    let country: String = row.get(3);
    let exit_ip: Option<String> = row.get(4);
    let link: Option<String> = row.get(5);
    let network_type: Option<String> = row.get(6);
    let risk: Option<String> = row.get(7);
    let human: Option<String> = row.get(8);
    let bot: Option<String> = row.get(9);
    let ip_source: Option<String> = row.get(10);

    let residential = match network_type.as_deref() {
        None => None,
        Some(kind) if NOISE.contains(&kind) => None,
        Some(kind) => Some(kind == "住宅IP"),
    };
    let human_value = human.map(|raw| number_from_text(&raw));
    let bot_value = bot.map(|raw| number_from_text(&raw));
    let human_preferred = match (human_value.as_ref(), bot_value.as_ref()) {
        (Some(Value::Number(a)), Some(Value::Number(b))) => {
            Value::Bool(a.as_f64().unwrap_or(0.0) > b.as_f64().unwrap_or(0.0))
        }
        _ => Value::Null,
    };
    let native = ip_source.as_deref().map(|source| source == "原生IP");

    json!({
        "id": identity,
        "name": name.unwrap_or_default(),
        "type": node_type.unwrap_or_default(),
        "country": country,
        "exit_ip": exit_ip,
        "link": link,
        "network_type": network_type,
        "residential": residential,
        "risk_score": risk.map(|raw| number_from_text(&raw)),
        "human_percent": human_value,
        "bot_percent": bot_value,
        "human_preferred": human_preferred,
        "native": native,
    })
}

pub fn number_from_text(raw: &str) -> Value {
    if raw.is_empty() {
        return Value::Number(0.into());
    }
    match raw.parse::<f64>() {
        Ok(value) => num_value(value),
        Err(_) => Value::Number(0.into()),
    }
}

/// Claims a nonce with a conditional upsert; `false` means it was replayed.
pub async fn claim_nonce(
    pool: &Arc<PgPool>,
    app_id: &str,
    nonce: &str,
    now: i64,
) -> Result<bool, String> {
    let conn = pool.get().await?;
    let claimed = conn
        .execute(
            "INSERT INTO node_explorer_open_api_nonces (app_id, nonce, expires_at) VALUES ($1, $2, $3)
             ON CONFLICT (app_id, nonce) DO UPDATE SET expires_at=excluded.expires_at
             WHERE node_explorer_open_api_nonces.expires_at<=$4",
            &[&app_id, &nonce, &(now + 601), &now],
        )
        .await
        .map_err(|err| format!("nonce: {err}"))?;
    Ok(claimed == 1)
}

static LAST_CLEANUP: AtomicU64 = AtomicU64::new(0);

pub async fn cleanup_nonces(pool: &Arc<PgPool>, now: i64) {
    let last = LAST_CLEANUP.load(Ordering::Relaxed);
    if last != 0 && now - last as i64 <= 60 {
        return;
    }
    LAST_CLEANUP.store(now as u64, Ordering::Relaxed);
    if let Ok(conn) = pool.get().await {
        let _ = conn
            .execute(
                "DELETE FROM node_explorer_open_api_nonces WHERE expires_at<=$1",
                &[&now],
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::number_from_text;
    use serde_json::json;

    #[test]
    fn open_numbers_are_normalised() {
        assert_eq!(number_from_text("88.5"), json!(88.5));
        assert_eq!(number_from_text("88.0"), json!(88));
        assert_eq!(number_from_text(""), json!(0));
    }
}
