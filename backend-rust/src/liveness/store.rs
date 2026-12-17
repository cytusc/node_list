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

const ACTIVE_SOURCE: &str = "(NOT n.source_managed OR EXISTS (SELECT 1 FROM node_explorer_active_source_members m WHERE m.identity=n.identity))";
const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS node_explorer_liveness_attempts (
 identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity) ON DELETE CASCADE,
 incarnation text NOT NULL, digest text NOT NULL, checked_at timestamptz NOT NULL,
 next_at timestamptz NOT NULL, payload jsonb NOT NULL
);
CREATE INDEX IF NOT EXISTS node_explorer_liveness_due ON node_explorer_liveness_attempts(next_at,identity);
CREATE TABLE IF NOT EXISTS node_explorer_exit_attempts (
 identity text PRIMARY KEY REFERENCES node_explorer_node_registry(identity) ON DELETE CASCADE,
 incarnation text NOT NULL, digest text NOT NULL, next_at timestamptz NOT NULL
);
-- Legacy writers used these columns; only remove them in the explicit cleanup.
DO $$ BEGIN
 IF EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='node_explorer_exit_attempts'::regclass AND attname='checked_at' AND NOT attisdropped) THEN
  ALTER TABLE node_explorer_exit_attempts ALTER COLUMN checked_at DROP NOT NULL;
 END IF;
 IF EXISTS (SELECT 1 FROM pg_attribute WHERE attrelid='node_explorer_exit_attempts'::regclass AND attname='payload' AND NOT attisdropped) THEN
  ALTER TABLE node_explorer_exit_attempts ALTER COLUMN payload DROP NOT NULL;
 END IF;
END $$;
"#;

#[derive(Clone)]
pub struct Candidate {
    pub identity: String,
    pub incarnation: String,
    pub digest: String,
    pub node: Value,
    pub echo_due: bool,
}

pub struct Completed {
    pub candidate: Candidate,
    pub liveness: CheckResult,
    pub exit: Option<crate::exitprobe::ProbeResult>,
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
    let sql = format!(
        r#"
        WITH work AS (
          SELECT n.identity,
            l.identity IS NULL OR l.incarnation<>n.incarnation OR l.digest<>n.digest AS fresh,
            n.available, coalesce(l.next_at,'-infinity'::timestamptz) AS due_at,
            x.identity IS NULL OR x.incarnation<>n.incarnation OR x.digest<>n.digest OR x.next_at<=now() AS echo_due
          FROM node_explorer_node_registry n
          LEFT JOIN node_explorer_liveness_attempts l USING(identity)
          LEFT JOIN node_explorer_exit_attempts x USING(identity)
          WHERE {ACTIVE_SOURCE}
        ), due AS (
          SELECT identity,echo_due,due_at,CASE WHEN fresh THEN 0 WHEN available THEN 1 ELSE 2 END AS priority
          FROM work WHERE fresh OR due_at<=now() OR (available AND echo_due)
        ), picked AS (
          SELECT identity,echo_due,
            (row_number() OVER(PARTITION BY priority ORDER BY due_at,identity)-1)
             / CASE WHEN priority=0 THEN 3 WHEN priority=1 THEN 2 ELSE 1 END AS wave,
            priority,due_at FROM due ORDER BY wave,priority,due_at,identity LIMIT $1
        )
        SELECT n.identity,n.incarnation,n.digest,n.node,p.echo_due
        FROM picked p JOIN node_explorer_node_registry n USING(identity)
        ORDER BY p.wave,p.priority,p.due_at,n.identity
    "#
    );
    let rows = conn
        .query(&sql, &[&(limit as i64)])
        .await
        .map_err(|err| format!("due query: {err}"))?;
    Ok(rows
        .into_iter()
        .map(|row| Candidate {
            identity: row.get(0),
            incarnation: row.get(1),
            digest: row.get(2),
            node: row.get(3),
            echo_due: row.get(4),
        })
        .collect())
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

/// One transaction per complete kernel batch. Lock only the candidate
/// registry rows, ordered by identity; discard results for superseded configs.
pub async fn save_batch(
    owner: &mut Client,
    completed: &[Completed],
    cfg: &super::LiveConfig,
) -> Result<(), String> {
    if completed.is_empty() {
        return Ok(());
    }
    let keys = json!(completed.iter().map(|done| json!({
        "identity":done.candidate.identity,"incarnation":done.candidate.incarnation,"digest":done.candidate.digest,
    })).collect::<Vec<_>>());
    let tx = owner
        .transaction()
        .await
        .map_err(|err| format!("begin batch: {err}"))?;
    let sql = format!(
        r#"
        SELECT n.identity, l.payload, e.ip,e.version
        FROM jsonb_to_recordset($1::jsonb) k(identity text,incarnation text,digest text)
        JOIN node_explorer_node_registry n ON n.identity=k.identity AND n.incarnation=k.incarnation AND n.digest=k.digest
        LEFT JOIN node_explorer_liveness_attempts l ON l.identity=n.identity AND l.incarnation=n.incarnation AND l.digest=n.digest
        LEFT JOIN node_explorer_exits e ON e.identity=n.identity
        WHERE {ACTIVE_SOURCE} ORDER BY n.identity FOR UPDATE OF n
    "#
    );
    let locked = tx
        .query(&sql, &[&keys])
        .await
        .map_err(|err| format!("registry batch lock: {err}"))?;
    let mut states = std::collections::HashMap::new();
    for row in locked {
        states.insert(
            row.get::<_, String>(0),
            (
                row.get::<_, Option<Value>>(1),
                row.get::<_, Option<String>>(2),
                row.get::<_, Option<i64>>(3),
            ),
        );
    }
    let now = Utc::now();
    let mut attempts = Vec::new();
    let mut connectivity = Vec::new();
    let mut exit_attempts = Vec::new();
    let mut exits = Vec::new();
    for done in completed {
        let candidate = &done.candidate;
        let Some((previous, old_ip, old_version)) = states.remove(&candidate.identity) else {
            continue;
        };
        let result = &done.liveness;
        let checked = parse_time(&result.checked_at).unwrap_or(now);
        let (last_failure, last_error, last_status, last_reason) =
            previous_streaks(previous.as_ref());
        let failures = if result.status == "unreachable" {
            last_failure + 1
        } else {
            0
        };
        let errors = if result.status == "config_error" {
            1 + if last_status == result.status
                && Some(last_reason.as_str()) == result.reason.as_deref()
            {
                last_error
            } else {
                0
            }
        } else {
            0
        };
        let delay = if failures > 0 {
            super::backoff(cfg.retry, failures, cfg.max_backoff)
        } else if errors > 0 {
            super::backoff(cfg.retry, errors, Duration::from_secs(3600))
        } else if result.status == "infrastructure" {
            cfg.retry
        } else {
            cfg.interval
        };
        let next = now + chrono_delay(delay);
        attempts.push(json!({
            "identity":candidate.identity,"incarnation":candidate.incarnation,"digest":candidate.digest,
            "checked_at":checked,"next_at":next,"payload":attempt_payload(result,failures,errors),
        }));

        if result.valid() && (result.reachable || failures >= 2) {
            connectivity.push(json!({
                "identity":candidate.identity,"checked_at":checked,"available":result.reachable,
                "payload":{
                    "reachable":result.reachable,"checkedAt":result.checked_at,
                    "probeTarget":result.probe_target,"targets":result.targets,"engine":result.engine,
                    "latencyMs":result.latency_ms,"status":result.status,"incarnation":candidate.incarnation,
                    "configDigest":candidate.digest,"error":if result.reachable {None} else {Some("target_unreachable")}
                }
            }));
        }

        if candidate.echo_due {
            let echo = done.exit.as_ref().filter(|echo| {
                echo.error.is_empty() && crate::exitprobe::public_ip(&echo.ip).is_some()
            });
            let delay = if echo.is_some() {
                cfg.exit_interval
            } else {
                cfg.exit_retry
            };
            exit_attempts.push(json!({
                "identity":candidate.identity,"incarnation":candidate.incarnation,"digest":candidate.digest,
                "next_at":now+chrono_delay(delay),
            }));
            if let Some(echo) = echo {
                let checked = parse_time(&echo.checked_at).unwrap_or(now);
                let version =
                    old_version.unwrap_or(1) + i64::from(old_ip.is_some_and(|ip| ip != echo.ip));
                exits.push(json!({
                    "identity":candidate.identity,"ip":echo.ip,"version":version,"checked_at":checked,
                    "payload":{
                        "ip":echo.ip,"endpoint":echo.endpoint,"source":"echo","checkedAt":echo.checked_at,
                        "probeMillis":echo.probe_millis,"incarnation":candidate.incarnation,"configDigest":candidate.digest,
                        "verified":true,"error":"","version":version,"addressFamily":if echo.ip.contains(':') {6} else {4}
                    }
                }));
            }
        }
    }
    if !attempts.is_empty() {
        tx.execute(r#"
            INSERT INTO node_explorer_liveness_attempts(identity,incarnation,digest,checked_at,next_at,payload)
            SELECT identity,incarnation,digest,checked_at,next_at,payload
            FROM jsonb_to_recordset($1::jsonb) i(identity text,incarnation text,digest text,checked_at timestamptz,next_at timestamptz,payload jsonb)
            ON CONFLICT(identity) DO UPDATE SET incarnation=EXCLUDED.incarnation,digest=EXCLUDED.digest,
              checked_at=EXCLUDED.checked_at,next_at=EXCLUDED.next_at,payload=EXCLUDED.payload
        "#,&[&json!(attempts)]).await.map_err(|err| format!("liveness attempt batch: {err}"))?;
    }
    if !connectivity.is_empty() {
        tx.execute(r#"
            WITH written AS (
              INSERT INTO node_explorer_connectivity(identity,checked_at,payload)
              SELECT identity,checked_at,payload FROM jsonb_to_recordset($1::jsonb) i(identity text,checked_at timestamptz,payload jsonb)
              ON CONFLICT(identity) DO UPDATE SET checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload
              RETURNING identity,payload
            )
            UPDATE node_explorer_node_registry n SET available=(written.payload->>'reachable')::boolean
            FROM written WHERE n.identity=written.identity AND n.available IS DISTINCT FROM (written.payload->>'reachable')::boolean
        "#,&[&json!(connectivity)]).await.map_err(|err| format!("connectivity batch: {err}"))?;
    }
    if !exit_attempts.is_empty() {
        tx.execute(r#"
            INSERT INTO node_explorer_exit_attempts(identity,incarnation,digest,next_at)
            SELECT identity,incarnation,digest,next_at FROM jsonb_to_recordset($1::jsonb) i(identity text,incarnation text,digest text,next_at timestamptz)
            ON CONFLICT(identity) DO UPDATE SET incarnation=EXCLUDED.incarnation,digest=EXCLUDED.digest,next_at=EXCLUDED.next_at
        "#,&[&json!(exit_attempts)]).await.map_err(|err| format!("exit attempt batch: {err}"))?;
    }
    if !exits.is_empty() {
        tx.execute(r#"
            INSERT INTO node_explorer_exits(identity,ip,version,checked_at,payload)
            SELECT identity,ip,version,checked_at,payload FROM jsonb_to_recordset($1::jsonb) i(identity text,ip text,version bigint,checked_at timestamptz,payload jsonb)
            ON CONFLICT(identity) DO UPDATE SET ip=EXCLUDED.ip,version=EXCLUDED.version,checked_at=EXCLUDED.checked_at,payload=EXCLUDED.payload
        "#,&[&json!(exits)]).await.map_err(|err| format!("exit observation batch: {err}"))?;
    }
    tx.commit()
        .await
        .map_err(|err| format!("commit probe batch: {err}"))
}

fn chrono_delay(delay: Duration) -> chrono::Duration {
    chrono::Duration::from_std(delay).unwrap_or_else(|_| chrono::Duration::seconds(60))
}

pub async fn heartbeat(owner: &Client, payload: Value) -> Result<(), String> {
    owner
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('node-liveness',now(),$1),('exit-provision',now(),$1)
             ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=node_explorer_service_status.payload || EXCLUDED.payload",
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
