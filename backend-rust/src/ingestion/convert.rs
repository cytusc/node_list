//! Node conversion bridge.
//!
//! The Sub-Store-compatible converter is still the single source of truth for
//! protocol parsing and share-link generation. It runs as a short-lived Node
//! process with a bounded heap (the only retained non-Rust runtime, and it is
//! not part of the steady-state footprint). Everything else -- validation,
//! identity, deduplication and persistence -- stays in Rust.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::LazyLock;

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::Semaphore;

pub const CONVERTER_VERSION: &str = "strict-v2/sub-store-2.44.2";
pub const MAX_INPUT: usize = 32 << 20;
const MAX_TOTAL: i64 = 50_000;

static SLOT: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(1));

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Converted {
    pub index: i32,
    pub fingerprint: String,
    pub canonical: String,
    pub config: Value,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub raw_link: String,
    #[serde(default)]
    pub generated_link: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Rejection {
    pub index: i32,
    pub code: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Conversion {
    pub version: String,
    #[serde(default)]
    pub nodes: Vec<Converted>,
    #[serde(default)]
    pub rejected: Vec<Rejection>,
    #[serde(default)]
    pub total: i64,
}

pub struct Converter {
    pub binary: String,
    pub script: PathBuf,
}

impl Default for Converter {
    fn default() -> Self {
        let root = crate::config::root();
        Converter {
            binary: crate::config::env("SOURCE_NODE_BIN", "node"),
            script: PathBuf::from(crate::config::env(
                "SOURCE_CONVERTER",
                &root
                    .join("services")
                    .join("node-source-converter")
                    .join("converter.mjs")
                    .to_string_lossy(),
            )),
        }
    }
}

impl Converter {
    pub async fn convert(&self, request: &Value) -> Result<Conversion, String> {
        self.convert_with_chunk(request, chunk_size()).await
    }

    async fn convert_with_chunk(
        &self,
        request: &Value,
        chunk: usize,
    ) -> Result<Conversion, String> {
        if let Some(parts) = split_request(request, chunk) {
            let mut conversions = Vec::with_capacity(parts.len());
            for part in parts {
                conversions.push(self.convert_one(&part).await?);
            }
            return merge(conversions);
        }
        self.convert_one(request).await
    }

    async fn convert_one(&self, request: &Value) -> Result<Conversion, String> {
        let input = serde_json::to_vec(request).map_err(|_| "source input invalid".to_string())?;
        if input.len() > MAX_INPUT {
            return Err("source input invalid or too large".into());
        }
        let _permit = tokio::time::timeout(std::time::Duration::from_secs(45), SLOT.acquire())
            .await
            .map_err(|_| "source conversion queue timed out".to_string())?
            .map_err(|_| "source conversion queue closed".to_string())?;

        let dir = tempfile::Builder::new()
            .prefix("node-source-convert-")
            .tempdir()
            .map_err(|_| "converter workspace unavailable".to_string())?;
        let script =
            std::path::absolute(&self.script).map_err(|_| "converter path invalid".to_string())?;
        let mut command = Command::new(&self.binary);
        command
            .arg(format!("--max-old-space-size={}", heap_mb()))
            .arg(&script)
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();
        // The converter needs no provider or database credentials. On Windows
        // dev hosts Node lives outside System32, so keep only PATH (which may
        // point at a version manager) instead of the full environment.
        let path = if cfg!(windows) {
            std::env::var("PATH").unwrap_or_else(|_| "C:\\Windows\\System32".to_string())
        } else {
            "/usr/local/bin:/usr/bin:/bin".to_string()
        };
        command
            .env("PATH", path)
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("TEMP", dir.path())
            .env("TMP", dir.path())
            .env("LANG", "C.UTF-8");
        if cfg!(windows) {
            if let Ok(system_root) = std::env::var("SystemRoot") {
                command.env("SystemRoot", system_root);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|err| format!("source conversion failed or timed out: {err}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(&input)
                .await
                .map_err(|_| "source conversion failed or timed out".to_string())?;
            drop(stdin);
        }
        let output =
            tokio::time::timeout(std::time::Duration::from_secs(45), child.wait_with_output())
                .await
                .map_err(|_| "source conversion failed or timed out".to_string())?
                .map_err(|_| "source conversion failed or timed out".to_string())?;
        if !output.status.success() || output.stdout.len() > 64 << 20 {
            return Err(format!(
                "source conversion failed or exceeded output limit (status {:?})",
                output.status.code()
            ));
        }
        let conversion: Conversion = serde_json::from_slice(&output.stdout).map_err(|err| {
            format!(
                "invalid converter response: {err} (stdout {} bytes)",
                output.stdout.len()
            )
        })?;
        if conversion.version != CONVERTER_VERSION
            || conversion.total < 0
            || conversion.total > MAX_TOTAL
            || (conversion.nodes.len() + conversion.rejected.len()) as i64 != conversion.total
        {
            return Err("invalid converter response".into());
        }
        Ok(conversion)
    }
}

fn chunk_size() -> usize {
    crate::config::var("SOURCE_CONVERT_CHUNK_SIZE")
        .and_then(|v| v.parse().ok())
        .unwrap_or(5_000usize)
        .clamp(1, 20_000)
}

fn heap_mb() -> usize {
    crate::config::var("SOURCE_NODE_HEAP_MB")
        .and_then(|v| v.parse().ok())
        .unwrap_or(128usize)
        .clamp(64, 512)
}

/// A 2–3万 node subscription is converted in bounded pieces. Each Node
/// process then carries at most `chunk` nodes, instead of one 20k-node heap.
fn split_request(request: &Value, chunk: usize) -> Option<Vec<Value>> {
    if let Some(items) = request.get("items").and_then(Value::as_array) {
        if items.len() > chunk {
            return Some(
                items
                    .chunks(chunk)
                    .map(|part| json!({"items": part}))
                    .collect(),
            );
        }
    }
    let text = request.get("text")?.as_str()?;
    split_text(text, chunk, 0)
}

fn split_text(text: &str, chunk: usize, depth: usize) -> Option<Vec<Value>> {
    // YAML subscriptions (`proxies:`) are split structurally, so each Node
    // invocation receives a valid document rather than a line fragment.
    if let Ok(yaml) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text) {
        if let Some(proxies) = yaml.get("proxies").and_then(|v| v.as_sequence()) {
            if proxies.len() > chunk {
                let mut parts = Vec::with_capacity(proxies.len().div_ceil(chunk));
                for slice in proxies.chunks(chunk) {
                    let mut map = serde_yaml_ng::Mapping::new();
                    map.insert(
                        serde_yaml_ng::Value::String("proxies".into()),
                        serde_yaml_ng::Value::Sequence(slice.to_vec()),
                    );
                    let document =
                        serde_yaml_ng::to_string(&serde_yaml_ng::Value::Mapping(map)).ok()?;
                    parts.push(json!({"text": document}));
                }
                return Some(parts);
            }
            // A valid YAML document with at most one chunk must not be split
            // by raw lines: its formatting spans multiple lines per proxy.
            return None;
        }
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    if lines.len() > chunk {
        return Some(
            lines
                .chunks(chunk)
                .map(|part| {
                    let items: Vec<Value> =
                        part.iter().map(|line| json!({"rawLink": line})).collect();
                    json!({"items": items})
                })
                .collect(),
        );
    }
    if depth == 0 && !text.contains('\n') && !text.contains("://") {
        if let Some(decoded) = decode_base64(text) {
            return split_text(&decoded, chunk, 1);
        }
    }
    None
}

fn decode_base64(text: &str) -> Option<String> {
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&compact)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&compact))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(&compact))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&compact))
        .ok()?;
    if bytes.len() > MAX_INPUT.saturating_mul(2) {
        return None;
    }
    let decoded = String::from_utf8(bytes).ok()?;
    (decoded.contains("://") || decoded.contains("proxies:")).then_some(decoded)
}

fn merge(parts: Vec<Conversion>) -> Result<Conversion, String> {
    let mut nodes = Vec::new();
    let mut rejected = Vec::new();
    let mut total = 0i64;
    for mut part in parts {
        if part.version != CONVERTER_VERSION
            || part.total < 0
            || (part.nodes.len() + part.rejected.len()) as i64 != part.total
        {
            return Err("invalid converter response".into());
        }
        let offset = total;
        for node in &mut part.nodes {
            node.index = node
                .index
                .checked_add(offset as i32)
                .ok_or_else(|| "converter index overflow".to_string())?;
        }
        for rejection in &mut part.rejected {
            rejection.index = rejection
                .index
                .checked_add(offset as i32)
                .ok_or_else(|| "converter index overflow".to_string())?;
        }
        total += part.total;
        nodes.extend(part.nodes);
        rejected.extend(part.rejected);
    }
    if total > MAX_TOTAL || (nodes.len() + rejected.len()) as i64 != total {
        return Err("invalid converter response".into());
    }
    Ok(Conversion {
        version: CONVERTER_VERSION.into(),
        nodes,
        rejected,
        total,
    })
}

pub fn digest(request: &Value) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let raw = serde_json::to_vec(request).map_err(|_| "source input invalid".to_string())?;
    let mut hasher = Sha256::new();
    hasher.update(format!("{CONVERTER_VERSION}\0").as_bytes());
    hasher.update(&raw);
    Ok(hex::encode(hasher.finalize()))
}

pub fn empty_request() -> Value {
    json!({"items": []})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires the Node converter runtime"]
    async fn converts_an_empty_batch() {
        let conversion = Converter::default()
            .convert(&empty_request())
            .await
            .expect("conversion");
        assert_eq!(conversion.version, CONVERTER_VERSION);
        assert_eq!(conversion.total, 0);
        assert!(conversion.nodes.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires the Node converter runtime"]
    async fn converts_a_vless_uri_and_rejects_a_bad_one() {
        let request = json!({"items": [
            {"rawLink": "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=example.com&type=ws&path=%2Fws#demo"},
            {"rawLink": "not-a-link"}
        ]});
        let conversion = Converter::default()
            .convert(&request)
            .await
            .expect("conversion");
        assert_eq!(conversion.total, 2);
        assert_eq!(conversion.nodes.len(), 1);
        assert_eq!(conversion.rejected.len(), 1);
        let node = &conversion.nodes[0];
        assert_eq!(node.index, 0);
        assert!(node.name.is_empty() || node.name == "demo");
        assert!(
            !node.raw_link.is_empty(),
            "a verified original link stays authoritative"
        );
        assert_eq!(node.config["type"], "vless");
        assert_eq!(node.config["server"], "example.com");
        assert_eq!(node.config["port"], 443);
    }

    #[tokio::test]
    #[ignore = "requires the Node converter runtime"]
    async fn converter_chunks_are_reindexed_across_processes() {
        let request = json!({"items": [
            {"rawLink": "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=example.com&type=ws&path=%2Fws#demo"},
            {"rawLink": "not-a-link"}
        ]});
        let conversion = Converter::default()
            .convert_with_chunk(&request, 1)
            .await
            .expect("chunked conversion");
        assert_eq!(conversion.total, 2);
        assert_eq!(conversion.nodes[0].index, 0);
        assert_eq!(conversion.rejected[0].index, 1);
    }

    #[tokio::test]
    #[ignore = "requires the Node converter runtime"]
    async fn converter_chunks_a_base64_text_subscription() {
        use base64::Engine;
        let text = base64::engine::general_purpose::STANDARD.encode(
            "vless://11111111-2222-3333-4444-555555555555@example.com:443?encryption=none&security=tls&sni=example.com&type=ws&path=%2Fws#demo\nnot-a-link",
        );
        let conversion = Converter::default()
            .convert_with_chunk(&json!({"text": text}), 1)
            .await
            .expect("base64 chunked conversion");
        assert_eq!(conversion.total, 2);
        assert_eq!(conversion.nodes[0].index, 0);
        assert_eq!(conversion.rejected[0].index, 1);
    }

    #[test]
    fn digest_binds_the_converter_version() {
        let request = empty_request();
        let first = digest(&request).expect("digest");
        assert_eq!(first.len(), 64);
        assert_ne!(
            first,
            digest(&json!({"items": [{"rawLink": "x"}]})).unwrap()
        );
    }

    #[test]
    fn splits_item_batches_at_the_configured_boundary() {
        let request = json!({"items": [
            {"rawLink": "vless://a"},
            {"rawLink": "vless://b"},
            {"rawLink": "vless://c"},
            {"rawLink": "vless://d"},
            {"rawLink": "vless://e"}
        ]});
        let parts = split_request(&request, 2).expect("chunked");
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0]["items"].as_array().unwrap().len(), 2);
        assert_eq!(parts[2]["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn splits_a_large_yaml_proxy_list_without_losing_the_header() {
        let text = "proxies:\n  - name: one\n    type: vless\n  - name: two\n    type: vmess\n  - name: three\n    type: trojan\n";
        let parts = split_text(text, 2, 0).expect("yaml chunks");
        assert_eq!(parts.len(), 2);
        for part in parts {
            let body = part["text"].as_str().unwrap();
            assert!(body.starts_with("proxies:"));
            let yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(body).unwrap();
            assert!(yaml.get("proxies").and_then(|v| v.as_sequence()).is_some());
        }
    }

    #[test]
    fn merge_rewrites_chunk_indexes_to_the_original_positions() {
        let part = |index: i32| Conversion {
            version: CONVERTER_VERSION.into(),
            nodes: vec![Converted {
                index,
                fingerprint: "f".into(),
                canonical: "{}".into(),
                config: json!({}),
                name: String::new(),
                raw_link: String::new(),
                generated_link: String::new(),
            }],
            rejected: vec![Rejection {
                index: index + 1,
                code: "invalid".into(),
            }],
            total: 2,
        };
        let merged = merge(vec![part(0), part(0)]).expect("merge");
        assert_eq!(merged.total, 4);
        assert_eq!(merged.nodes[0].index, 0);
        assert_eq!(merged.nodes[1].index, 2);
        assert_eq!(merged.rejected[0].index, 1);
        assert_eq!(merged.rejected[1].index, 3);
    }
}
