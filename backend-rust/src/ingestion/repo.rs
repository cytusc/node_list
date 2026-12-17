//! Transactional source publication.
//!
//! Never mutates availability, incarnation, exit, attributes or work tables.
//! A completed batch supersedes the previous complete batch for that source;
//! a partial batch leaves the previous complete batch current.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use super::convert::{CONVERTER_VERSION, Conversion, Converted};
use crate::domain;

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

fn outcome(status: &str) -> SaveOutcome {
    match status {
        "complete" => SaveOutcome::Complete,
        "partial" => SaveOutcome::Partial,
        _ => SaveOutcome::Rejected,
    }
}

pub async fn unchanged(
    client: &Client,
    source: &str,
    digest: &str,
) -> Result<Option<SaveOutcome>, String> {
    client
        .query_opt(
            "SELECT status FROM node_explorer_source_snapshots WHERE source=$1 AND digest=$2",
            &[&source, &digest],
        )
        .await
        .map(|row| row.map(|row| outcome(row.get::<_, &str>(0))))
        .map_err(|err| format!("source version read: {err}"))
}

pub async fn save(
    client: &mut Client,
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
    let mut nodes = BTreeMap::<&str, &Converted>::new();
    for node in &result.nodes {
        if node.index < 0
            || node.index >= result.total as i32
            || !positions.insert(node.index)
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
        match nodes.get(node.fingerprint.as_str()) {
            Some(previous) if previous.canonical != node.canonical => {
                return Err("connection fingerprint collision".into());
            }
            Some(previous) if !previous.raw_link.is_empty() || node.raw_link.is_empty() => {}
            _ => {
                nodes.insert(&node.fingerprint, node);
            }
        }
    }
    for rejection in &result.rejected {
        if rejection.index < 0
            || rejection.index >= result.total as i32
            || !positions.insert(rejection.index)
            || !matches!(
                rejection.code.as_str(),
                "invalid" | "incomplete" | "unsupported" | "unrepresentable"
            )
        {
            return Err("invalid rejection".into());
        }
    }

    let tx = client
        .transaction()
        .await
        .map_err(|err| format!("begin source publication: {err}"))?;
    tx.batch_execute("SET LOCAL statement_timeout = '60s'; SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('source-ingest-write'));")
        .await.map_err(|err| format!("source publication lock: {err}"))?;
    if let Some(row) = tx
        .query_opt(
            "SELECT status FROM node_explorer_source_snapshots WHERE source=$1 AND digest=$2",
            &[&source, &digest],
        )
        .await
        .map_err(|err| format!("source version read: {err}"))?
    {
        return Ok(outcome(row.get::<_, &str>(0)));
    }

    let status = if nodes.is_empty() {
        "rejected"
    } else if result.rejected.is_empty() {
        "complete"
    } else {
        "partial"
    };
    let mut identities = Vec::<String>::with_capacity(nodes.len());
    let nodes: Vec<_> = nodes.values().copied().collect();
    // Bound JSON packets and use set operations, not a DB round trip per node.
    for chunk in nodes.chunks(500) {
        let keys: Vec<_> = chunk.iter().map(|v| v.fingerprint.as_str()).collect();
        let rows = tx.query(
            "SELECT fingerprint,identity,canonical FROM node_explorer_source_connections WHERE version=$1 AND fingerprint=ANY($2::text[])",
            &[&result.version,&keys],
        ).await.map_err(|err| format!("lookup source connections: {err}"))?;
        let mut known = HashMap::<String, (String, String)>::new();
        for row in rows {
            known.insert(row.get(0), (row.get(1), row.get(2)));
        }
        let mut incoming = Vec::with_capacity(chunk.len());
        let mut legacy = Vec::new();
        for converted in chunk {
            if let Some((_, canonical)) = known.get(&converted.fingerprint) {
                if canonical != &converted.canonical {
                    return Err("connection fingerprint collision".into());
                }
            } else if let Ok(material) = serde_json::from_str::<Value>(&converted.canonical) {
                if material.get("uri").is_none()
                    && let Some(config) = material.get("config")
                {
                    legacy.push(json!({"fp":converted.fingerprint,"config":config}));
                }
            }
        }
        let adopted: HashMap<String, String> = if legacy.is_empty() {
            HashMap::new()
        } else {
            let rows=tx.query(r#"
                WITH matches AS (
                  SELECT i.fp,r.identity FROM jsonb_to_recordset($1::jsonb) i(fp text,config jsonb)
                  CROSS JOIN LATERAL (
                    SELECT r.identity FROM node_explorer_node_registry r
                    WHERE md5(((r.node->'rawConfig')-'name'-'sub_tag')::text)=md5(i.config::text)
                      AND (r.node->'rawConfig')-'name'-'sub_tag'=i.config
                      AND NOT EXISTS(SELECT 1 FROM node_explorer_source_connections c WHERE c.identity=r.identity)
                    ORDER BY r.identity LIMIT 2
                  ) r
                ), unique_fp AS (
                  SELECT fp,min(identity) AS identity FROM matches GROUP BY fp HAVING count(*)=1
                )
                SELECT fp,identity FROM unique_fp WHERE identity IN (
                  SELECT identity FROM unique_fp GROUP BY identity HAVING count(*)=1
                )"#, &[&json!(legacy)]).await.map_err(|err| format!("legacy adoption: {err}"))?;
            rows.into_iter().map(|r| (r.get(0), r.get(1))).collect()
        };
        for converted in chunk {
            let known_row = known.get(&converted.fingerprint);
            let identity = known_row
                .map(|(id, _)| id.clone())
                .or_else(|| adopted.get(&converted.fingerprint).cloned())
                .unwrap_or_else(|| format!("src1:{}", converted.fingerprint));
            identities.push(identity.clone());
            incoming.push(json!({
                "identity":identity,"fp":converted.fingerprint,"canonical":converted.canonical,
                "node":render_node(source,converted)?,"raw_link":converted.raw_link,
                "fresh":known_row.is_none(),
            }));
        }
        let incoming = json!(incoming);
        tx.execute(r#"
            INSERT INTO node_explorer_node_registry(identity,node,source_managed)
            SELECT identity,node,true FROM jsonb_to_recordset($1::jsonb) i(identity text,node jsonb,fresh boolean)
            WHERE fresh ORDER BY identity ON CONFLICT(identity) DO NOTHING
        "#, &[&incoming]).await.map_err(|err| format!("insert source nodes: {err}"))?;
        tx.execute(r#"
            INSERT INTO node_explorer_source_connections(version,fingerprint,canonical,identity)
            SELECT $2,fp,canonical,identity FROM jsonb_to_recordset($1::jsonb) i(identity text,fp text,canonical text,fresh boolean)
            WHERE fresh ORDER BY identity
        "#, &[&incoming,&result.version]).await.map_err(|err| format!("insert connection keys: {err}"))?;
        tx.execute(r#"
            UPDATE node_explorer_node_registry r SET node=r.node||jsonb_build_object('rawLink',i.raw_link)
            FROM jsonb_to_recordset($1::jsonb) i(identity text,raw_link text)
            WHERE r.identity=i.identity AND coalesce(r.node->>'rawLink','')='' AND i.raw_link<>''
        "#, &[&incoming]).await.map_err(|err| format!("backfill source links: {err}"))?;
    }

    if status == "complete" {
        // Absence in one source is not enough if a different source still
        // lists the identity. An empty, failed or partial source never retires.
        tx.execute("DELETE FROM node_explorer_source_members WHERE source=$1 AND NOT(identity=ANY($2::text[]))",
            &[&source,&identities]).await.map_err(|err| format!("retire absent source members: {err}"))?;
    }
    if !identities.is_empty() {
        tx.execute("INSERT INTO node_explorer_source_members(source,identity) SELECT $1,unnest($2::text[]) ON CONFLICT DO NOTHING",
            &[&source,&identities]).await.map_err(|err| format!("publish source members: {err}"))?;
        // In upgraded databases only a confirmed complete sighting transfers
        // legacy identities into the new membership lifecycle.
        if status == "complete" {
            tx.execute("UPDATE node_explorer_node_registry SET source_managed=true WHERE NOT source_managed AND identity=ANY($1::text[])",
                &[&identities]).await.map_err(|err| format!("adopt source lifecycle: {err}"))?;
        }
    }
    tx.execute("INSERT INTO node_explorer_source_snapshots(source,digest,status) VALUES($1,$2,$3) ON CONFLICT(source) DO UPDATE SET digest=EXCLUDED.digest,status=EXCLUDED.status",
        &[&source,&digest,&status]).await.map_err(|err| format!("publish source digest: {err}"))?;
    tx.commit()
        .await
        .map_err(|err| format!("publish source commit: {err}"))?;
    Ok(outcome(status))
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
