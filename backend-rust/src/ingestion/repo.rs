//! Transactional source publication.
//!
//! Never mutates availability, incarnation, exit, attributes or work tables.
//! A completed batch supersedes the previous complete batch for that source;
//! a partial batch leaves the previous complete batch current.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use super::convert::{CONVERTER_VERSION, Conversion, Converted};
use crate::domain;
use crate::store::PgPool;

pub const SCHEMA_SQL: &str = include_str!("../../db/ingestion.sql");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Complete,
    Partial,
    Rejected,
}

fn render_node(source: &str, converted: &Converted) -> Result<Value, String> {
    let config = converted
        .config
        .as_object()
        .ok_or_else(|| "invalid converted node".to_string())?;
    let mut node = domain::summarize_proxy(config);
    node.insert("rawConfig".into(), converted.config.clone());
    if !converted.raw_link.is_empty() {
        node.insert("rawLink".into(), Value::String(converted.raw_link.clone()));
    }
    if !converted.generated_link.is_empty() {
        node.insert(
            "generatedLink".into(),
            Value::String(converted.generated_link.clone()),
        );
    }
    node.insert("name".into(), Value::String(converted.name.clone()));
    node.insert("subTag".into(), Value::String(source.into()));
    Ok(Value::Object(node))
}

pub async fn save(
    client: &mut Client,
    pool: &Arc<PgPool>,
    source: &str,
    digest: &str,
    result: &Conversion,
) -> Result<SaveOutcome, String> {
    if source.is_empty()
        || source.len() > 100
        || result.version != CONVERTER_VERSION
        || result.total < 0
        || result.total > 50_000
        || (result.nodes.len() + result.rejected.len()) as i64 != result.total
    {
        return Err("invalid source batch".into());
    }
    let mut positions = HashSet::new();
    for node in &result.nodes {
        if !positions.insert(node.index) {
            return Err("duplicate converted position".into());
        }
    }
    for rejection in &result.rejected {
        if rejection.index < 0
            || rejection.index >= result.total as i32
            || !positions.insert(rejection.index)
        {
            return Err("invalid rejection position".into());
        }
        match rejection.code.as_str() {
            "invalid" | "incomplete" | "unsupported" | "unrepresentable" => {}
            _ => return Err("invalid rejection code".into()),
        }
    }

    let tx = client
        .transaction()
        .await
        .map_err(|err| format!("begin: {err}"))?;
    tx.batch_execute("SET LOCAL statement_timeout = '5min'")
        .await
        .map_err(|err| format!("timeout: {err}"))?;
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('source-ingest-write'))",
        &[],
    )
    .await
    .map_err(|err| format!("ingest lock: {err}"))?;

    let status = if result.rejected.len() > 0 {
        "partial"
    } else if result.nodes.is_empty() {
        "rejected"
    } else {
        "complete"
    };

    let existing: Option<String> = tx
        .query_opt(
            "SELECT status FROM node_explorer_source_batches WHERE source=$1 AND digest=$2",
            &[&source, &digest],
        )
        .await
        .map_err(|err| format!("existing batch: {err}"))?
        .map(|row| row.get(0));
    if let Some(existing) = existing {
        if existing == "complete" {
            tx.execute(
                "UPDATE node_explorer_source_occurrences SET current=(digest=$2) WHERE source=$1 AND current<>(digest=$2)",
                &[&source, &digest],
            )
            .await
            .map_err(|err| format!("occurrences current: {err}"))?;
        }
        tx.execute(
            "UPDATE node_explorer_source_batches SET fetched_at=now() WHERE source=$1 AND digest=$2",
            &[&source, &digest],
        )
        .await
        .map_err(|err| format!("batch refresh: {err}"))?;
        tx.commit().await.map_err(|err| format!("commit: {err}"))?;
        spawn_prune(pool, source);
        return Ok(match existing.as_str() {
            "rejected" => SaveOutcome::Rejected,
            "partial" => SaveOutcome::Partial,
            _ => SaveOutcome::Complete,
        });
    }

    if status == "complete" {
        tx.execute(
            "UPDATE node_explorer_source_occurrences SET current=false WHERE source=$1 AND current",
            &[&source],
        )
        .await
        .map_err(|err| format!("supersede occurrences: {err}"))?;
    }

    let mut nodes = Vec::with_capacity(result.nodes.len());
    let mut seen = HashSet::new();
    for node in &result.nodes {
        if node.index < 0
            || node.index >= result.total as i32
            || !seen.insert(node.index)
            || node.fingerprint.len() != 64
            || (node.raw_link.is_empty() && node.generated_link.is_empty())
        {
            return Err("invalid converted node".into());
        }
        let mut hasher = Sha256::new();
        hasher.update(format!("{CONVERTER_VERSION}\0").as_bytes());
        hasher.update(node.canonical.as_bytes());
        if hex::encode(hasher.finalize()) != node.fingerprint {
            return Err("invalid connection fingerprint".into());
        }
        nodes.push(render_node(source, node)?);
    }

    tx.execute(
        "INSERT INTO node_explorer_source_batches(source,digest,version,status,total,accepted,rejected) VALUES($1,$2,$3,$4,$5,$6,$7)",
        &[
            &source,
            &digest,
            &result.version,
            &status,
            &(result.total as i32),
            &(nodes.len() as i32),
            &(result.rejected.len() as i32),
        ],
    )
    .await
    .map_err(|err| format!("batch insert: {err}"))?;

    for (index, converted) in result.nodes.iter().enumerate() {
        let mut id = format!("src1:{}", converted.fingerprint);
        let found: Option<(String, String)> = tx
            .query_opt(
                "SELECT identity,canonical FROM node_explorer_source_connections WHERE version=$1 AND fingerprint=$2",
                &[&result.version, &converted.fingerprint],
            )
            .await
            .map_err(|err| format!("connection lookup: {err}"))?
            .map(|row| (row.get(0), row.get(1)));
        match found {
            Some((identity, canonical)) => {
                if canonical != converted.canonical {
                    return Err("connection fingerprint collision".into());
                }
                id = identity;
            }
            None => {
                // Adopt only one byte-equivalent strict-config legacy record.
                if let Some(material) = converted
                    .canonical
                    .parse::<Value>()
                    .ok()
                    .and_then(|value| value.as_object().cloned())
                {
                    if !material.contains_key("uri") {
                        if let Some(config) = material.get("config") {
                            let rows = tx
                                .query(
                                    "SELECT r.identity FROM node_explorer_node_registry r WHERE md5(((r.node->'rawConfig')-'name'-'sub_tag')::text)=md5($1::jsonb::text) AND (r.node->'rawConfig')-'name'-'sub_tag'=$1::jsonb AND NOT EXISTS(SELECT 1 FROM node_explorer_source_connections c WHERE c.identity=r.identity) ORDER BY r.identity LIMIT 2",
                                    &[config],
                                )
                                .await
                                .map_err(|err| format!("legacy adoption: {err}"))?;
                            if rows.len() == 1 {
                                id = rows[0].get(0);
                            }
                        }
                    }
                }
                tx.execute(
                    "INSERT INTO node_explorer_node_registry(identity,node,available) VALUES($1,$2,false) ON CONFLICT(identity) DO NOTHING",
                    &[&id, &nodes[index]],
                )
                .await
                .map_err(|err| format!("registry insert: {err}"))?;
                tx.execute(
                    "INSERT INTO node_explorer_source_connections(version,fingerprint,canonical,identity) VALUES($1,$2,$3,$4)",
                    &[&result.version, &converted.fingerprint, &converted.canonical, &id],
                )
                .await
                .map_err(|err| format!("connection insert: {err}"))?;
            }
        }

        // Keep the first complete config and URI. The WHERE guard avoids
        // rewriting the whole node JSON on every refresh when rawLink is
        // already present or the source did not provide one.
        tx.execute(
            "UPDATE node_explorer_node_registry SET node=node || jsonb_build_object('rawLink',$2::text)
             WHERE identity=$1 AND coalesce(node->>'rawLink','')='' AND $2<>''",
            &[&id, &converted.raw_link],
        )
        .await
        .map_err(|err| format!("raw link update: {err}"))?;
        tx.execute(
            "INSERT INTO node_explorer_source_occurrences(source,digest,position,identity,name) VALUES($1,$2,$3,$4,$5)",
            &[&source, &digest, &converted.index, &id, &converted.name],
        )
        .await
        .map_err(|err| format!("occurrence insert: {err}"))?;
    }

    tx.commit().await.map_err(|err| format!("commit: {err}"))?;
    spawn_prune(pool, source);

    Ok(match status {
        "partial" => SaveOutcome::Partial,
        "rejected" => SaveOutcome::Rejected,
        _ => SaveOutcome::Complete,
    })
}

const KEEP_SQL: &str = r#"
WITH keep AS (
  SELECT digest FROM (
    SELECT digest FROM node_explorer_source_batches
    WHERE source=$1
    ORDER BY fetched_at DESC, digest DESC
    LIMIT $2
  ) newest
  UNION
  SELECT digest FROM node_explorer_source_occurrences
  WHERE source=$1 AND current
),
old AS (
  SELECT b.digest FROM node_explorer_source_batches b
  WHERE b.source=$1
    AND NOT EXISTS (SELECT 1 FROM keep WHERE keep.digest=b.digest)
)
"#;

fn spawn_prune(pool: &Arc<PgPool>, source: &str) {
    let pool = pool.clone();
    let source = source.to_string();
    tokio::spawn(async move {
        let mut client = match pool.settings().dedicated("node-source-prune").await {
            Ok(client) => client,
            Err(err) => {
                tracing::warn!(error = %err, source, "source retention connection failed");
                return;
            }
        };
        prune(&mut client, &source).await;
    });
}

/// Keeps the newest N batches plus the digest that currently feeds the live
/// view. Without this the 2C2G host accumulates every historical occurrence
/// of every 2–3万-node subscription refresh.
async fn prune(client: &mut Client, source: &str) {
    let keep = crate::config::var("SOURCE_BATCH_RETENTION")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(2)
        .clamp(1, 50);
    let result: Result<(), String> = async {
        let tx = client
            .transaction()
            .await
            .map_err(|err| format!("prune begin: {err}"))?;
        tx.batch_execute("SET LOCAL statement_timeout = '5min'")
            .await
            .map_err(|err| format!("prune timeout: {err}"))?;
        // Serialize with a concurrent save; the source service's save uses
        // the same transaction-scoped key.
        tx.execute(
            "SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('source-ingest-write'))",
            &[],
        )
        .await
        .map_err(|err| format!("prune lock: {err}"))?;
        tx.execute(
            &format!("{KEEP_SQL}DELETE FROM node_explorer_source_occurrences o USING old WHERE o.source=$1 AND o.digest=old.digest"),
            &[&source, &keep],
        )
        .await
        .map_err(|err| format!("prune occurrences: {err}"))?;
        tx.execute(
            &format!("{KEEP_SQL}DELETE FROM node_explorer_source_batches b USING old WHERE b.source=$1 AND b.digest=old.digest"),
            &[&source, &keep],
        )
        .await
        .map_err(|err| format!("prune batches: {err}"))?;
        tx.commit().await.map_err(|err| format!("prune commit: {err}"))?;
        Ok(())
    }
    .await;
    if let Err(err) = result {
        tracing::warn!(error = %err, source, "source retention prune failed");
    }
}

pub async fn heartbeat(client: &Client, warning: &str, running: bool) -> Result<(), String> {
    let mut payload = Map::new();
    payload.insert("running".into(), Value::Bool(running));
    payload.insert("error".into(), Value::String(String::new()));
    payload.insert("sourceWarning".into(), Value::String(warning.into()));
    payload.insert(
        "peakRssMb".into(),
        Value::Number(crate::runtime::peak_rss_mb().into()),
    );
    client
        .execute(
            "INSERT INTO node_explorer_service_status(service,updated_at,payload) VALUES('source-ingest',now(),$1) ON CONFLICT(service) DO UPDATE SET updated_at=EXCLUDED.updated_at,payload=EXCLUDED.payload",
            &[&Value::Object(payload)],
        )
        .await
        .map_err(|err| format!("heartbeat: {err}"))?;
    Ok(())
}

pub async fn mark_stopped(client: &Client) {
    let _ = client
        .execute(
            "UPDATE node_explorer_service_status SET payload=payload || '{\"running\":false}'::jsonb WHERE service='source-ingest'",
            &[],
        )
        .await;
}

/// Source names that currently have at least one accepted occurrence.
pub async fn source_identities(client: &Client) -> Result<HashMap<String, i64>, String> {
    let rows = client
        .query(
            "SELECT source,count(*) FROM node_explorer_source_occurrences WHERE current GROUP BY source",
            &[],
        )
        .await
        .map_err(|err| format!("source stats: {err}"))?;
    Ok(rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}
