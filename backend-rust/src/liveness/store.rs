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
 SELECT n.identity,n.incarnation,n.digest,n.node,n.available,
  a.identity AS attempt_id,a.incarnation AS attempt_incarnation,a.digest AS attempt_digest,
  coalesce((a.payload->>'successStreak')::int,0) AS streak,
  coalesce(a.next_at,'-infinity'::timestamptz) AS due_at
 FROM node_explorer_node_registry n
 LEFT JOIN node_explorer_liveness_attempts a USING(identity)
)
SELECT identity,incarnation,digest,node FROM (
 SELECT identity,incarnation,digest,node,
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

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS node_explorer_liveness_attempts (
 identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity) ON DELETE CASCADE,
 incarnation text NOT NULL, digest text NOT NULL, checked_at timestamptz NOT NULL,
 next_at timestamptz NOT NULL, payload jsonb NOT NULL
);
CREATE INDEX IF NOT EXISTS node_explorer_liveness_due ON node_explorer_liveness_attempts(next_at,identity);
"#;

#[derive(Clone)]
pub struct Candidate {
    pub identity: String,
    pub incarnation: String,
    pub digest: String,
    pub node: Value,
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
    client
        .batch_execute(SCHEMA_SQL)
        .await
        .map_err(|err| format!("schema: {err}"))?;
    Ok(client)
}

pub async fn due(pool: &Arc<PgPool>, limit: usize) -> Result<Vec<Candidate>, String> {
    let conn = pool.get().await?;
    let rows = conn
        .query(DUE_SQL, &[&(limit as i64)])
        .await
        .map_err(|err| format!("due query: {err}"))?;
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

pub async fn save(
    owner: &Client,
    identity: &str,
    incarnation: &str,
    digest: &str,
    result: &CheckResult,
    interval: Duration,
    max_backoff: Duration,
) -> Result<(), String> {
    let checked = parse_time(&result.checked_at).unwrap_or_else(Utc::now);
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
        max_backoff,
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

#[allow(clippy::too_many_arguments)]
async fn save_inner(
    owner: &Client,
    identity: &str,
    incarnation: &str,
    digest: &str,
    result: &CheckResult,
    interval: Duration,
    max_backoff: Duration,
    checked: DateTime<Utc>,
) -> Result<(), String> {
    let row = owner
        .query_opt(
            "SELECT identity FROM node_explorer_node_registry
             WHERE identity=$1 AND incarnation=$2 AND digest=$3 FOR UPDATE",
            &[&identity, &incarnation, &digest],
        )
        .await
        .map_err(|err| format!("registry lock: {err}"))?;
    if row.is_none() {
        return Ok(());
    }

    let previous: Option<Value> = owner
        .query_opt(
            "SELECT payload FROM node_explorer_liveness_attempts WHERE identity=$1 AND incarnation=$2 AND digest=$3",
            &[&identity, &incarnation, &digest],
        )
        .await
        .map_err(|err| format!("previous attempt: {err}"))?
        .map(|row| row.get(0));
    let (last_failure, last_error, last_status, last_reason) = previous_streaks(previous.as_ref());

    let mut failure_streak = 0i64;
    let mut error_streak = 0i64;
    if result.status == "unreachable" {
        failure_streak = last_failure + 1;
    } else if result.status == "config_error" {
        error_streak = 1;
        if last_status == result.status && last_reason == result.reason.clone().unwrap_or_default()
        {
            error_streak += last_error;
        }
    }

    let mut delay = interval;
    if failure_streak > 0 {
        delay = super::backoff(interval, failure_streak, max_backoff);
    } else if error_streak > 0 {
        delay = super::backoff(interval, error_streak, Duration::from_secs(3600));
    } else if result.status == "infrastructure" && !interval.is_zero() {
        let jitter = interval.as_millis() as u64 / 5;
        let extra = if jitter > 0 {
            (Utc::now().timestamp_subsec_micros() as u64) % (jitter + 1)
        } else {
            0
        };
        delay = interval + Duration::from_millis(extra);
    }
    let next_at = Utc::now()
        + chrono::Duration::from_std(delay).unwrap_or_else(|_| chrono::Duration::seconds(60));

    let payload = attempt_payload(result, failure_streak, error_streak);
    owner
        .execute(
            "INSERT INTO node_explorer_liveness_attempts(identity,incarnation,digest,checked_at,next_at,payload)
             VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(identity) DO UPDATE SET incarnation=EXCLUDED.incarnation,digest=EXCLUDED.digest,
             checked_at=EXCLUDED.checked_at,next_at=EXCLUDED.next_at,payload=EXCLUDED.payload",
            &[&identity, &incarnation, &digest, &checked, &next_at, &payload],
        )
        .await
        .map_err(|err| format!("attempt upsert: {err}"))?;

    if result.valid() && (result.reachable || failure_streak >= 2) {
        let state = json!({
            "reachable": result.reachable,
            "checkedAt": result.checked_at,
            "probeTarget": result.probe_target,
            "targets": result.targets,
            "engine": result.engine,
            "latencyMs": result.latency_ms,
            "status": result.status,
            "incarnation": incarnation,
            "configDigest": digest,
            "error": if result.reachable { Value::Null } else { Value::String("target_unreachable".into()) },
        });
        owner
            .execute(
                "INSERT INTO node_explorer_connectivity(identity,checked_at,payload) VALUES($1,$2,$3)
                 ON CONFLICT(identity) DO UPDATE SET checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload",
                &[&identity, &checked, &state],
            )
            .await
            .map_err(|err| format!("connectivity upsert: {err}"))?;
        owner
            .execute(
                "UPDATE node_explorer_node_registry SET available=$2 WHERE identity=$1 AND available<>$2",
                &[&identity, &result.reachable],
            )
            .await
            .map_err(|err| format!("availability update: {err}"))?;
    }
    Ok(())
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
