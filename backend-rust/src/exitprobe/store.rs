//! Persistence for the exit probe.
//!
//! The exit mapping is versioned: a verified new address increments the version
//! only when the address changed; a failed echo keeps the previous verified IP
//! and increments `failureStreak` (capped at 16).

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use tokio_postgres::Client;

use super::{ProbeResult, public_ip};
use crate::store::PgPool;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS node_explorer_exit_attempts (
 identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity) ON DELETE CASCADE,
 incarnation text NOT NULL,digest text NOT NULL,checked_at timestamptz NOT NULL,next_at timestamptz NOT NULL,payload jsonb
);
-- Legacy rows were a full copy of the exit verdict that nothing read. Keep the
-- column nullable for one release so an old Go writer can still roll back, but
-- Rust no longer writes it.
ALTER TABLE node_explorer_exit_attempts ALTER COLUMN payload DROP NOT NULL;
CREATE INDEX IF NOT EXISTS node_explorer_exit_due ON node_explorer_exit_attempts(next_at,identity);
"#;

#[derive(Clone)]
pub struct Candidate {
    pub identity: String,
    pub incarnation: String,
    pub digest: String,
    pub node: Value,
}

pub async fn acquire(pool: &Arc<PgPool>) -> Result<Client, String> {
    let client = pool.settings().dedicated("node-exit").await?;
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-explorer-service:exit-provision'))",
            &[],
        )
        .await
        .map_err(|err| format!("advisory lock: {err}"))?
        .get(0);
    if !locked {
        return Err("exit-provision already running".into());
    }
    client
        .batch_execute(SCHEMA_SQL)
        .await
        .map_err(|err| format!("schema: {err}"))?;
    Ok(client)
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn text(payload: &Value, key: &str) -> String {
    payload
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn number(payload: &Value, key: &str) -> i64 {
    payload.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub async fn save(
    owner: &Client,
    identity: &str,
    incarnation: &str,
    digest: &str,
    result: &ProbeResult,
    interval: Duration,
) -> Result<(), String> {
    let checked = parse_time(&result.checked_at).unwrap_or_else(Utc::now);
    if result.error.is_empty() && public_ip(&result.ip).is_none() {
        return Err("invalid_exit_result".into());
    }
    owner
        .batch_execute("BEGIN")
        .await
        .map_err(|err| format!("begin: {err}"))?;
    let outcome = save_inner(
        owner,
        identity,
        incarnation,
        digest,
        result,
        interval,
        checked,
    )
    .await;
    match outcome {
        Ok(()) => {
            owner
                .batch_execute("COMMIT")
                .await
                .map_err(|err| format!("commit: {err}"))?;
            Ok(())
        }
        Err(err) => {
            let _ = owner.batch_execute("ROLLBACK").await;
            Err(err)
        }
    }
}

async fn save_inner(
    owner: &Client,
    identity: &str,
    incarnation: &str,
    digest: &str,
    result: &ProbeResult,
    interval: Duration,
    checked: DateTime<Utc>,
) -> Result<(), String> {
    let row = owner
        .query_opt(
            "SELECT identity FROM node_explorer_node_registry WHERE identity=$1 AND available AND incarnation=$2 AND digest=$3 FOR UPDATE",
            &[&identity, &incarnation, &digest],
        )
        .await
        .map_err(|err| format!("registry lock: {err}"))?;
    if row.is_none() {
        return Ok(());
    }

    owner
        .execute(
            "INSERT INTO node_explorer_exit_attempts(identity,incarnation,digest,checked_at,next_at) VALUES($1,$2,$3,$4,$5)
             ON CONFLICT(identity) DO UPDATE SET incarnation=EXCLUDED.incarnation,digest=EXCLUDED.digest,checked_at=EXCLUDED.checked_at,next_at=EXCLUDED.next_at",
            &[
                &identity,
                &incarnation,
                &digest,
                &checked,
                &(Utc::now() + chrono::Duration::from_std(interval).unwrap_or_else(|_| chrono::Duration::seconds(1800))),
            ],
        )
        .await
        .map_err(|err| format!("attempt upsert: {err}"))?;

    let previous_row = owner
        .query_opt(
            "SELECT payload,version,ip FROM node_explorer_exits WHERE identity=$1",
            &[&identity],
        )
        .await
        .map_err(|err| format!("previous exit: {err}"))?;
    let (mut payload, version, old_ip) = match previous_row {
        Some(row) => {
            let payload: Value = row.get(0);
            let version: i64 = row.get(1);
            let ip: String = row.get(2);
            (payload, version, ip)
        }
        None => (Value::Object(Map::new()), 0i64, String::new()),
    };
    if !payload.is_object() {
        payload = Value::Object(Map::new());
    }
    let previous_ip = {
        let ip = text(&payload, "ip");
        if ip.is_empty() { old_ip } else { ip }
    };
    payload["ip"] = Value::String(previous_ip.clone());

    // A failed echo is an attempt, not a new exit observation. Keep the last
    // verified mapping and its original timestamp.
    if !result.error.is_empty()
        && payload
            .get("verified")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        && text(&payload, "incarnation") == incarnation
    {
        return Ok(());
    }

    // Preserve the old IP's country before replacing the mapping.
    let old_payload = payload.clone();
    owner
        .execute(
            "UPDATE node_explorer_exits e SET pinned_country=upper(c.country)
             FROM LATERAL (SELECT coalesce(
               (SELECT nullif(a.payload->>'country','') FROM node_explorer_ip_attributes a
                WHERE a.ip=$2 AND a.payload->>'ip'=$2),nullif($3::jsonb->>'country','')) AS country) c
             WHERE e.identity=$1 AND e.pinned_country IS NULL AND c.country ~ '^[a-zA-Z]{2}$'",
            &[&identity, &previous_ip, &old_payload],
        )
        .await
        .map_err(|err| format!("pin country: {err}"))?;

    let verified = result.error.is_empty() && !result.ip.is_empty();
    let mut next_version = version.max(1);
    let previous_incarnation = text(&payload, "incarnation");
    let mut new_ip = result.ip.clone();
    let mut endpoint = result.endpoint.clone();
    let family: i64;
    let mut failure = 0i64;
    let country = text(&payload, "country");
    if verified {
        if version > 0 && previous_ip != new_ip {
            next_version += 1;
        }
        family = if new_ip.contains(':') { 6 } else { 4 };
    } else {
        new_ip = previous_ip.clone();
        endpoint = text(&payload, "endpoint");
        family = number(&payload, "addressFamily");
        failure = 1;
        if previous_incarnation == incarnation {
            failure = (number(&payload, "failureStreak") + 1).min(16);
        }
    }
    let state = json!({
        "ip": new_ip,
        "endpoint": endpoint,
        "source": "echo",
        "checkedAt": &result.checked_at,
        "probeMillis": result.probe_millis,
        "incarnation": incarnation,
        "verified": verified,
        "error": &result.error,
        "version": next_version,
        "addressFamily": family,
        "failureStreak": failure,
        "country": if country.is_empty() { Value::Null } else { Value::String(country) },
    });
    owner
        .execute(
            "INSERT INTO node_explorer_exits(identity,ip,version,checked_at,payload) VALUES($1,$2,$3,$4,$5)
             ON CONFLICT(identity) DO UPDATE SET ip=EXCLUDED.ip,version=EXCLUDED.version,checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload",
            &[&identity, &new_ip, &next_version, &checked, &state],
        )
        .await
        .map_err(|err| format!("exit upsert: {err}"))?;
    Ok(())
}

pub async fn heartbeat(
    owner: &Client,
    running: bool,
    error: &str,
    cycle_started_at: &str,
    duration_seconds: u64,
) -> Result<(), String> {
    owner
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('exit-provision',now(),$1)
             ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=EXCLUDED.payload",
            &[&json!({
                "running": running,
                "error": error,
                "cycleStartedAt": cycle_started_at,
                "lastDurationSeconds": duration_seconds,
                "peakRssMb": crate::runtime::peak_rss_mb(),
            })],
        )
        .await
        .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

/// Refresh the liveness timestamp without discarding the cycle metadata.
///
/// A round can hold a 200-item batch for more than the 90-second freshness
/// window (16 workers × 15-second probes), so writing only at round boundaries
/// makes an otherwise healthy service look stale in the UI. This touch keeps
/// the existing `cycleStartedAt` / `lastDurationSeconds` fields intact.
pub async fn touch(owner: &Client) -> Result<(), String> {
    owner
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload)
             VALUES('exit-provision',now(),'{\"running\":true,\"error\":\"\"}'::jsonb)
             ON CONFLICT(service) DO UPDATE
             SET updated_at=now(),
                 payload=node_explorer_service_status.payload ||
                         '{\"running\":true,\"error\":\"\"}'::jsonb",
            &[],
        )
        .await
        .map_err(|err| format!("heartbeat touch: {err}"))?;
    Ok(())
}
