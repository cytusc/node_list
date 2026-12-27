//! Transactional source publication.
//!
//! Never mutates availability, incarnation, exit, attributes or work tables.
//! A completed batch supersedes the previous complete batch for that source;
//! a partial batch leaves the previous complete batch current.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Transaction};

use super::convert::{CONVERTER_VERSION, Conversion, Converted};
use crate::domain;
use crate::store::PgPool;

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

struct Pending<'a> {
    converted: &'a Converted,
    node: Value,
    raw_link: String,
    legacy_config: Option<Value>,
}

/// Validate the frozen conversion result and collapse duplicate fingerprints
/// within one batch. The original per-node loop let the first occurrence win
/// and only backfilled a missing `rawLink`; preserve that ordering here so
/// batched set-based writes produce the same registry rows.
fn prepare_nodes<'a>(source: &str, result: &'a Conversion) -> Result<Vec<Pending<'a>>, String> {
    let mut positions = HashSet::new();
    let mut order: Vec<String> = Vec::new();
    let mut by_fingerprint: HashMap<String, Pending<'a>> = HashMap::new();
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
        if let Some(previous) = by_fingerprint.get_mut(&node.fingerprint) {
            if previous.converted.canonical != node.canonical {
                return Err("connection fingerprint collision".into());
            }
            if previous.raw_link.is_empty() && !node.raw_link.is_empty() {
                previous.raw_link = node.raw_link.clone();
                if let Some(object) = previous.node.as_object_mut() {
                    object.insert("rawLink".into(), Value::String(node.raw_link.clone()));
                }
            }
            continue;
        }
        let legacy_config = node
            .canonical
            .parse::<Value>()
            .ok()
            .and_then(|value| value.as_object().cloned())
            .and_then(|material| {
                if material.contains_key("uri") {
                    None
                } else {
                    material.get("config").cloned()
                }
            });
        by_fingerprint.insert(
            node.fingerprint.clone(),
            Pending {
                converted: node,
                node: render_node(source, node)?,
                raw_link: node.raw_link.clone(),
                legacy_config,
            },
        );
        order.push(node.fingerprint.clone());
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
    Ok(order
        .into_iter()
        .filter_map(|fingerprint| by_fingerprint.remove(&fingerprint))
        .collect())
}

async fn begin_write(client: &mut Client) -> Result<Transaction<'_>, String> {
    let tx = client
        .transaction()
        .await
        .map_err(|err| format!("begin: {err}"))?;
    tx.batch_execute(
        "SET LOCAL statement_timeout = '5min';
         SELECT pg_advisory_xact_lock(hashtext(current_schema()),hashtext('source-ingest-write'));",
    )
    .await
    .map_err(|err| format!("ingest lock: {err}"))?;
    Ok(tx)
}

fn outcome(status: &str) -> SaveOutcome {
    match status {
        "partial" => SaveOutcome::Partial,
        "rejected" => SaveOutcome::Rejected,
        _ => SaveOutcome::Complete,
    }
}

async fn touch_batch(
    tx: &Transaction<'_>,
    source: &str,
    digest: &str,
) -> Result<Option<SaveOutcome>, String> {
    tx.query_opt(
        "UPDATE node_explorer_source_batches SET fetched_at=now()
         WHERE source=$1 AND digest=$2 RETURNING status",
        &[&source, &digest],
    )
    .await
    .map(|row| row.map(|r| outcome(r.get(0))))
    .map_err(|err| format!("batch refresh: {err}"))
}

pub async fn refresh_existing(
    client: &mut Client,
    pool: &Arc<PgPool>,
    source: &str,
    digest: &str,
) -> Result<Option<SaveOutcome>, String> {
    if source.is_empty() || source.len() > 100 {
        return Err("invalid source batch".into());
    }
    let tx = begin_write(client).await?;
    let existing = touch_batch(&tx, source, digest).await?;
    tx.commit().await.map_err(|err| format!("commit: {err}"))?;
    if existing.is_some() {
        spawn_prune(pool, source);
    }
    Ok(existing)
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

    let tx = begin_write(client).await?;
    let status = if result.rejected.len() > 0 {
        "partial"
    } else if result.nodes.is_empty() {
        "rejected"
    } else {
        "complete"
    };

    // Recheck under the write lock after conversion.
    if let Some(existing) = touch_batch(&tx, source, digest).await? {
        tx.commit().await.map_err(|err| format!("commit: {err}"))?;
        spawn_prune(pool, source);
        return Ok(existing);
    }

    let pending = prepare_nodes(source, result)?;
    tx.execute(
        "INSERT INTO node_explorer_source_batches(source,digest,version,status,total,accepted,rejected) VALUES($1,$2,$3,$4,$5,$6,$7)",
        &[
            &source,
            &digest,
            &result.version,
            &status,
            &(result.total as i32),
            &(result.nodes.len() as i32),
            &(result.rejected.len() as i32),
        ],
    )
    .await
    .map_err(|err| format!("batch insert: {err}"))?;

    let mut claimed = HashSet::<String>::new();
    for chunk in pending.chunks(500) {
        let keys: Vec<&str> = chunk
            .iter()
            .map(|entry| entry.converted.fingerprint.as_str())
            .collect();
        let known_rows = tx
            .query(
                "SELECT fingerprint,identity,canonical FROM node_explorer_source_connections
                 WHERE version=$1 AND fingerprint=ANY($2::text[])",
                &[&result.version, &keys],
            )
            .await
            .map_err(|err| format!("connection lookup: {err}"))?;
        let mut known = HashMap::<String, (String, String)>::new();
        for row in known_rows {
            known.insert(row.get(0), (row.get(1), row.get(2)));
        }
        for entry in chunk {
            if let Some((_, canonical)) = known.get(&entry.converted.fingerprint) {
                if canonical != &entry.converted.canonical {
                    return Err("connection fingerprint collision".into());
                }
            }
        }

        let legacy: Vec<Value> = chunk
            .iter()
            .filter(|entry| {
                !known.contains_key(&entry.converted.fingerprint) && entry.legacy_config.is_some()
            })
            .map(|entry| {
                json!({
                    "fp": entry.converted.fingerprint.clone(),
                    "config": entry.legacy_config.clone(),
                })
            })
            .collect();
        let mut adopted = HashMap::<String, Vec<String>>::new();
        if !legacy.is_empty() {
            let rows = tx
                .query(
                    r#"WITH matches AS (
                        SELECT i.fp, r.identity
                        FROM jsonb_to_recordset($1::jsonb) i(fp text, config jsonb)
                        CROSS JOIN LATERAL (
                          SELECT r.identity FROM node_explorer_node_registry r
                          WHERE md5(((r.node->'rawConfig')-'name'-'sub_tag')::text)=md5(i.config::text)
                            AND (r.node->'rawConfig')-'name'-'sub_tag'=i.config
                            AND NOT EXISTS (
                              SELECT 1 FROM node_explorer_source_connections c WHERE c.identity=r.identity
                            )
                          ORDER BY r.identity LIMIT 2
                        ) r
                      )
                      SELECT fp, identity FROM matches"#,
                    &[&json!(legacy)],
                )
                .await
                .map_err(|err| format!("legacy adoption: {err}"))?;
            for row in rows {
                adopted
                    .entry(row.get::<_, String>(0))
                    .or_default()
                    .push(row.get::<_, String>(1));
            }
        }

        let mut rows = Vec::with_capacity(chunk.len());
        for entry in chunk {
            let fingerprint = entry.converted.fingerprint.clone();
            let known_row = known.get(&fingerprint);
            let identity = if let Some((identity, _)) = known_row {
                identity.clone()
            } else if let Some(candidates) = adopted.get(&fingerprint) {
                if candidates.len() == 1 && !claimed.contains(&candidates[0]) {
                    candidates[0].clone()
                } else {
                    format!("src1:{fingerprint}")
                }
            } else {
                format!("src1:{fingerprint}")
            };
            if known_row.is_none() {
                if !claimed.insert(identity.clone()) {
                    return Err("connection identity collision".into());
                }
            }
            rows.push((
                identity,
                fingerprint,
                entry.converted.canonical.clone(),
                entry.node.clone(),
                entry.raw_link.clone(),
                known_row.is_none(),
            ));
        }
        let fresh: Vec<Value> = rows
            .iter()
            .filter(|row| row.5)
            .map(|row| json!({"identity": row.0.clone(), "node": row.3.clone()}))
            .collect();
        if !fresh.is_empty() {
            tx.execute(
                "INSERT INTO node_explorer_node_registry(identity,node,available)
                 SELECT identity,node,false
                 FROM jsonb_to_recordset($1::jsonb) i(identity text,node jsonb)
                 ORDER BY identity ON CONFLICT(identity) DO NOTHING",
                &[&json!(fresh)],
            )
            .await
            .map_err(|err| format!("registry insert: {err}"))?;
        }
        let connections: Vec<Value> = rows
            .iter()
            .filter(|row| row.5)
            .map(|row| {
                json!({
                    "identity": row.0.clone(),
                    "fingerprint": row.1.clone(),
                    "canonical": row.2.clone(),
                })
            })
            .collect();
        if !connections.is_empty() {
            tx.execute(
                "INSERT INTO node_explorer_source_connections(version,fingerprint,canonical,identity)
                 SELECT $2,fingerprint,canonical,identity
                 FROM jsonb_to_recordset($1::jsonb) i(identity text,fingerprint text,canonical text)
                 ORDER BY identity ON CONFLICT DO NOTHING",
                &[&json!(connections), &result.version],
            )
            .await
            .map_err(|err| format!("connection insert: {err}"))?;
        }
        // Keep the first complete config and URI. The WHERE guard avoids
        // rewriting the whole node JSON on every refresh when rawLink is
        // already present or the source did not provide one.
        let links: Vec<Value> = rows
            .iter()
            .filter(|row| !row.4.is_empty())
            .map(|row| json!({"identity": row.0.clone(), "raw_link": row.4.clone()}))
            .collect();
        if !links.is_empty() {
            tx.execute(
                "UPDATE node_explorer_node_registry r
                 SET node=r.node || jsonb_build_object('rawLink', i.raw_link)
                 FROM jsonb_to_recordset($1::jsonb) i(identity text, raw_link text)
                 WHERE r.identity=i.identity
                   AND coalesce(r.node->>'rawLink','')=''
                   AND i.raw_link<>''",
                &[&json!(links)],
            )
            .await
            .map_err(|err| format!("raw link update: {err}"))?;
        }
    }

    tx.commit().await.map_err(|err| format!("commit: {err}"))?;
    spawn_prune(pool, source);

    Ok(outcome(status))
}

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

/// Keeps the newest N batches for each source. Without this the 2C2G host
/// accumulates every historical source refresh forever.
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
            "WITH old AS (
               SELECT digest FROM node_explorer_source_batches
               WHERE source=$1
               ORDER BY fetched_at DESC, digest DESC
               OFFSET $2
             )
             DELETE FROM node_explorer_source_batches b
             USING old WHERE b.source=$1 AND b.digest=old.digest",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn converted(index: i32, name: &str, raw_link: &str) -> Converted {
        let config = json!({"type": "socks5", "server": "127.0.0.1", "port": 1080});
        let canonical = json!({"config": config}).to_string();
        let mut hasher = Sha256::new();
        hasher.update(format!("{CONVERTER_VERSION}\0").as_bytes());
        hasher.update(canonical.as_bytes());
        Converted {
            index,
            fingerprint: hex::encode(hasher.finalize()),
            canonical,
            config,
            name: name.into(),
            raw_link: raw_link.into(),
            generated_link: String::new(),
        }
    }

    fn conversion(nodes: Vec<Converted>) -> Conversion {
        Conversion {
            version: CONVERTER_VERSION.into(),
            total: nodes.len() as i64,
            nodes,
            rejected: vec![],
        }
    }

    #[test]
    fn prepare_collapses_duplicate_fingerprints_and_backfills_raw_link() {
        let mut first = converted(0, "first", "");
        first.generated_link = "socks5://127.0.0.1:1080#first".into();
        let nodes = vec![
            first,
            converted(1, "second", "socks5://127.0.0.1:1080#second"),
        ];
        let batch = conversion(nodes);
        let pending = prepare_nodes("source", &batch).expect("prepare");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].raw_link, "socks5://127.0.0.1:1080#second");
        assert_eq!(pending[0].node["name"], "first");
        assert_eq!(pending[0].node["rawLink"], "socks5://127.0.0.1:1080#second");
    }

    #[test]
    fn prepare_rejects_invalid_fingerprint() {
        let mut node = converted(0, "a", "socks5://127.0.0.1:1080#a");
        node.fingerprint = "0".repeat(64);
        let batch = conversion(vec![node]);
        let result = prepare_nodes("source", &batch);
        assert_eq!(
            result.err().as_deref(),
            Some("invalid connection fingerprint")
        );
    }
}
