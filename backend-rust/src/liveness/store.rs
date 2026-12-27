//! Persistence for the liveness service.
//!
//! Contract highlights copied from `internal/liveness/store.go`:
//!   * `due` interleaves available and non-available nodes 3:1;
//!   * `save` revalidates identity/incarnation/digest under `FOR UPDATE`;
//!   * a single unreachable round keeps the previous positive verdict;
//!   * a lost advisory lock means another writer owns the queue.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio_postgres::Client;

use super::CheckResult;
use crate::store::PgPool;

pub const DUE_SQL: &str = r#"
WITH base AS (
 SELECT n.identity,n.incarnation,n.digest,n.available,
  a.identity AS attempt_id,a.incarnation AS attempt_incarnation,a.digest AS attempt_digest,
  coalesce((a.payload->>'successStreak')::int,0) AS streak,
  coalesce(a.next_at,'-infinity'::timestamptz) AS due_at
 FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_liveness_attempts a USING(identity)
)
SELECT identity FROM (
 SELECT identity,
  CASE WHEN attempt_id IS NULL OR attempt_incarnation<>incarnation OR attempt_digest<>digest OR (NOT available AND streak>=1) THEN 0
   WHEN available THEN 1 ELSE 2 END AS prio,
  CASE WHEN NOT available AND streak>=1 THEN 0 ELSE 1 END AS subprio,
  due_at
 FROM base
 WHERE attempt_id IS NULL OR attempt_incarnation<>incarnation OR attempt_digest<>digest OR due_at<=now()
) s
ORDER BY (row_number() OVER (PARTITION BY prio ORDER BY subprio,due_at,identity)-1)
 / CASE WHEN prio=0 THEN 3 WHEN prio=1 THEN 2 ELSE 1 END,
 prio,subprio,due_at,identity LIMIT $1
"#;

pub const DUE_COUNT_SQL: &str = r#"
SELECT count(*)
 FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_liveness_attempts a USING(identity)
 WHERE (a.identity IS NULL OR a.incarnation<>n.incarnation OR a.digest<>n.digest OR a.next_at<=now())
"#;

#[derive(Clone)]
pub struct Candidate {
    pub identity: String,
    pub incarnation: String,
    pub digest: String,
    pub node: Value,
}

pub struct Completed {
    pub identity: String,
    pub incarnation: String,
    pub digest: String,
    pub result: CheckResult,
}

pub async fn acquire(pool: &Arc<PgPool>) -> Result<Client, String> {
    let client = pool.settings().dedicated("node-liveness").await?;
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-liveness'))",
            &[],
        )
        .await
        .map_err(|err| format!("advisory lock: {err}"))?
        .get(0);
    if !locked {
        return Err("node-liveness already running".into());
    }
    Ok(client)
}

pub async fn due(pool: &Arc<PgPool>, limit: usize) -> Result<Vec<String>, String> {
    let conn = pool.get().await?;
    let rows = conn
        .query(DUE_SQL, &[&(limit as i64)])
        .await
        .map_err(|err| format!("due query: {err}"))?;
    Ok(rows.into_iter().map(|row| row.get(0)).collect())
}

// Fetch configuration only for the next batch, in the scheduler's priority order.
pub async fn load_candidates(
    conn: &Client,
    identities: &[String],
) -> Result<Vec<Candidate>, String> {
    let rows = conn
        .query(
            "SELECT n.identity, n.incarnation, n.digest, n.node
             FROM unnest($1::text[]) WITH ORDINALITY AS k(identity, ord)
             JOIN node_explorer_node_registry n USING(identity)
             ORDER BY k.ord",
            &[&identities],
        )
        .await
        .map_err(|err| format!("liveness candidates: {err}"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(Candidate {
            identity: row.get(0),
            incarnation: row.get(1),
            digest: row.get(2),
            node: row.get(3),
        });
    }
    Ok(out)
}

pub async fn due_count(pool: &Arc<PgPool>) -> Result<i64, String> {
    let conn = pool.get().await?;
    conn.query_one(DUE_COUNT_SQL, &[])
        .await
        .map(|row| row.get(0))
        .map_err(|err| format!("due count: {err}"))
}

fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn previous_streaks(payload: Option<&Value>) -> (i64, i64, String, String) {
    let Some(payload) = payload else {
        return (0, 0, String::new(), String::new());
    };
    (
        payload
            .get("failureStreak")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        payload
            .get("errorStreak")
            .and_then(Value::as_i64)
            .unwrap_or(0),
        payload
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        payload
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    )
}

/// Only the four fields the scheduler reads on the next pass. Probe metadata
/// (`targets`, `engine`, latency, reachable) is already stored once in
/// `node_explorer_connectivity` when it becomes the current verdict.
fn attempt_payload(result: &CheckResult, failure_streak: i64, error_streak: i64) -> Value {
    json!({
        "status": result.status,
        "reason": result.reason,
        "failureStreak": failure_streak,
        "errorStreak": error_streak,
    })
}

fn next_delay(
    result: &CheckResult,
    failure_streak: i64,
    error_streak: i64,
    interval: Duration,
    max_backoff: Duration,
    now: DateTime<Utc>,
) -> Duration {
    if failure_streak > 0 {
        super::backoff(interval, failure_streak, max_backoff)
    } else if error_streak > 0 {
        super::backoff(interval, error_streak, Duration::from_secs(3600))
    } else if result.status == "infrastructure" && !interval.is_zero() {
        let jitter = interval.as_millis() as u64 / 5;
        let extra = if jitter > 0 {
            (now.timestamp_subsec_micros() as u64) % (jitter + 1)
        } else {
            0
        };
        interval + Duration::from_millis(extra)
    } else {
        interval
    }
}

/// One transaction per complete kernel chunk instead of five statements and
/// one commit per probed node. Registry rows are locked in identity order so
/// superseded configs are discarded and concurrent writers stay deadlock-free.
pub async fn save_batch(
    owner: &mut Client,
    completed: &[Completed],
    interval: Duration,
    max_backoff: Duration,
) -> Result<i64, String> {
    if completed.is_empty() {
        return Ok(0);
    }
    let keys = json!(completed
        .iter()
        .map(|done| json!({
            "identity": done.identity,
            "incarnation": done.incarnation,
            "digest": done.digest,
        }))
        .collect::<Vec<_>>());
    let tx = owner
        .transaction()
        .await
        .map_err(|err| format!("begin batch: {err}"))?;
    let rows = tx
        .query(
            "SELECT n.identity, l.payload
             FROM jsonb_to_recordset($1::jsonb) k(identity text,incarnation text,digest text)
             JOIN node_explorer_node_registry n
               ON n.identity=k.identity AND n.incarnation=k.incarnation AND n.digest=k.digest
             LEFT JOIN node_explorer_liveness_attempts l
               ON l.identity=n.identity AND l.incarnation=n.incarnation AND l.digest=n.digest
             ORDER BY n.identity FOR UPDATE OF n",
            &[&keys],
        )
        .await
        .map_err(|err| format!("registry batch lock: {err}"))?;
    let mut states: std::collections::HashMap<String, Option<Value>> = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let now = Utc::now();
    let mut attempts = Vec::with_capacity(completed.len());
    let mut connectivity = Vec::new();
    for done in completed {
        let Some(previous) = states.remove(&done.identity) else {
            continue;
        };
        let result = &done.result;
        let checked = parse_time(&result.checked_at).unwrap_or(now);
        let (last_failure, last_error, last_status, last_reason) =
            previous_streaks(previous.as_ref());
        let failure_streak = if result.status == "unreachable" {
            last_failure + 1
        } else {
            0
        };
        let error_streak = if result.status == "config_error" {
            1 + if last_status == result.status
                && last_reason == result.reason.clone().unwrap_or_default()
            {
                last_error
            } else {
                0
            }
        } else {
            0
        };
        let delay = next_delay(result, failure_streak, error_streak, interval, max_backoff, now);
        let next_at = now
            + chrono::Duration::from_std(delay).unwrap_or_else(|_| chrono::Duration::seconds(60));
        attempts.push(json!({
            "identity": done.identity,
            "incarnation": done.incarnation,
            "digest": done.digest,
            "checked_at": checked,
            "next_at": next_at,
            "payload": attempt_payload(result, failure_streak, error_streak),
        }));
        if result.valid() && (result.reachable || failure_streak >= 2) {
            connectivity.push(json!({
                "identity": done.identity,
                "checked_at": checked,
                "payload": {
                    "reachable": result.reachable,
                    "checkedAt": result.checked_at,
                    "probeTarget": result.probe_target,
                    "targets": result.targets,
                    "engine": result.engine,
                    "latencyMs": result.latency_ms,
                    "status": result.status,
                    "incarnation": done.incarnation,
                    "configDigest": done.digest,
                    "error": if result.reachable { Value::Null } else { Value::String("target_unreachable".into()) },
                },
            }));
        }
    }
    if !attempts.is_empty() {
        tx.execute(
            "INSERT INTO node_explorer_liveness_attempts(identity,incarnation,digest,checked_at,next_at,payload)
             SELECT identity,incarnation,digest,checked_at,next_at,payload
             FROM jsonb_to_recordset($1::jsonb) i(identity text,incarnation text,digest text,checked_at timestamptz,next_at timestamptz,payload jsonb)
             ON CONFLICT(identity) DO UPDATE SET incarnation=EXCLUDED.incarnation,digest=EXCLUDED.digest,
               checked_at=EXCLUDED.checked_at,next_at=EXCLUDED.next_at,payload=EXCLUDED.payload",
            &[&json!(attempts)],
        )
        .await
        .map_err(|err| format!("liveness attempt batch: {err}"))?;
    }
    if !connectivity.is_empty() {
        tx.execute(
            "WITH written AS (
               INSERT INTO node_explorer_connectivity(identity,checked_at,payload)
               SELECT identity,checked_at,payload
               FROM jsonb_to_recordset($1::jsonb) i(identity text,checked_at timestamptz,payload jsonb)
               ON CONFLICT(identity) DO UPDATE SET checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload
               RETURNING identity,payload
             )
             UPDATE node_explorer_node_registry n
             SET available=(written.payload->>'reachable')::boolean
             FROM written
             WHERE n.identity=written.identity
               AND n.available IS DISTINCT FROM (written.payload->>'reachable')::boolean",
            &[&json!(connectivity)],
        )
        .await
        .map_err(|err| format!("connectivity batch: {err}"))?;
    }
    tx.commit()
        .await
        .map_err(|err| format!("commit batch: {err}"))?;
    Ok(attempts.len() as i64)
}

pub async fn heartbeat(owner: &Client, payload: Value) -> Result<(), String> {
    owner
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('node-liveness',now(),$1)
             ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=EXCLUDED.payload",
            &[&payload],
        )
        .await
        .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

pub async fn heartbeat_owner(owner: &Client, running: bool, error: &str) -> Result<(), String> {
    heartbeat(
        owner,
        json!({
            "running": running,
            "error": error,
            "counts": {},
            "lastCompletedAt": Value::Null,
        }),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn previous_payload_defaults() {
        assert_eq!(previous_streaks(None), (0, 0, String::new(), String::new()));
        let payload =
            json!({"failureStreak": 3, "errorStreak": 1, "status": "config_error", "reason": "x"});
        assert_eq!(
            previous_streaks(Some(&payload)),
            (3, 1, "config_error".into(), "x".into())
        );
    }

    #[test]
    fn attempt_payload_keeps_only_scheduler_fields() {
        let result = CheckResult {
            status: "unreachable".into(),
            reason: Some("target_unreachable".into()),
            targets: vec!["https://a".into(), "https://b".into()],
            engine: "xray".into(),
            latency_ms: 999,
            ..Default::default()
        };
        let payload = attempt_payload(&result, 2, 0);
        assert_eq!(payload["status"], "unreachable");
        assert_eq!(payload["failureStreak"], 2);
        assert!(payload.get("targets").is_none());
        assert!(payload.get("engine").is_none());
        assert!(payload.get("latencyMs").is_none());
    }
}
