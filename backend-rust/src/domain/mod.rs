//! Shared node model helpers.
//!
//! The canonical stored shape is the `node` jsonb produced by the ingest
//! service: a Clash-style proxy config under `rawConfig`, plus presentation
//! fields. Liveness and exit only need `rawConfig` (or a share link fallback).

use serde_json::{Map, Value};

pub mod sharelink;

pub type Proxy = Map<String, Value>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    InvalidNode,
    InvalidConfig,
    InvalidEndpoint,
    Unsupported(&'static str),
}

impl DecodeError {
    /// Fixed diagnostic codes only; link values and credentials never appear.
    pub fn code(self) -> String {
        match self {
            DecodeError::InvalidNode => "invalid_node".to_string(),
            DecodeError::InvalidConfig => "invalid_config".to_string(),
            DecodeError::InvalidEndpoint => "invalid_endpoint".to_string(),
            DecodeError::Unsupported(code) => format!("share_link_{code}"),
        }
    }
}

fn text(proxy: &Proxy, key: &str) -> String {
    match proxy.get(key) {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(_) => String::new(),
    }
}

/// Decodes the stored node JSON into a Clash-style proxy map.
///
/// `rawConfig` wins; a share link is only a legacy fallback, matching the Go
/// decoder. `port` is normalised to a number because the kernels reject
/// string ports in some transports.
pub fn decode_proxy(node: &Value) -> Result<Proxy, DecodeError> {
    let object = node.as_object().ok_or(DecodeError::InvalidNode)?;
    let mut proxy = match object.get("rawConfig").and_then(Value::as_object) {
        Some(config) if !config.is_empty() => config.clone(),
        _ => {
            let link = text(object, "rawLink");
            let link = if link.is_empty() {
                text(object, "generatedLink")
            } else {
                link
            };
            if link.is_empty() {
                return Err(DecodeError::InvalidConfig);
            }
            sharelink::parse(&link).map_err(|code| DecodeError::Unsupported(code))?
        }
    };

    let server = text(&proxy, "server");
    let port_raw = text(&proxy, "port");
    let port: i64 = port_raw.parse().map_err(|_| DecodeError::InvalidEndpoint)?;
    if server.is_empty() || !(1..=65535).contains(&port) {
        return Err(DecodeError::InvalidEndpoint);
    }
    proxy.insert("port".into(), Value::Number(port.into()));
    proxy.insert("name".into(), Value::String("probe".into()));
    Ok(proxy)
}

/// Masks credentials before a node is logged or embedded in an error payload.
pub fn redact(node: &Value) -> Value {
    const SENSITIVE: [&str; 6] = [
        "rawLink",
        "generatedLink",
        "rawConfig",
        "uuid",
        "password",
        "auth",
    ];
    match node {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, value) in map {
                if SENSITIVE.contains(&key.as_str()) {
                    out.insert(key.clone(), Value::String("[redacted]".into()));
                } else {
                    out.insert(key.clone(), redact(value));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(redact).collect()),
        other => other.clone(),
    }
}

/// Mirrors `domain.SummarizeProxy`: the stored `node` object carries a compact
/// presentation summary next to the raw Clash config. Field presence matters:
/// `tls`, `udp` and `speed` are always rendered, everything else is omitted
/// when empty.
pub fn summarize_proxy(proxy: &Proxy) -> Map<String, Value> {
    let node_type = text(proxy, "type");
    let quic = matches!(node_type.as_str(), "hysteria" | "hysteria2" | "tuic");
    let reality = proxy
        .get("reality-opts")
        .and_then(Value::as_object)
        .is_some_and(|opts| !opts.is_empty());
    let tls = matches!(node_type.as_str(), "trojan" | "anytls")
        || quic
        || truthy(proxy, "tls")
        || reality;
    let sni = if tls {
        let servername = text(proxy, "servername");
        if servername.is_empty() {
            text(proxy, "sni")
        } else {
            servername
        }
    } else {
        String::new()
    };
    let mut network = text(proxy, "network");
    if network.is_empty() {
        network = if quic {
            "quic".into()
        } else if node_type == "wireguard" {
            "udp".into()
        } else {
            "tcp".into()
        };
    }

    let details = detail_rows(proxy);
    let mut node = Map::new();
    for (key, value) in [
        ("name", text(proxy, "name")),
        ("type", node_type.clone()),
        ("server", text(proxy, "server")),
        ("port", text(proxy, "port")),
        ("sni", sni),
        ("network", network),
    ] {
        if !value.is_empty() {
            node.insert(key.into(), Value::String(value));
        }
    }
    node.insert("tls".into(), Value::Bool(tls));
    if reality {
        node.insert("reality".into(), Value::Bool(true));
    }
    node.insert("udp".into(), Value::Bool(quic || truthy(proxy, "udp")));
    node.insert("speed".into(), Value::from(0.0));
    if !details.is_empty() {
        node.insert("details".into(), Value::Array(details));
    }
    node
}

fn truthy(proxy: &Proxy, key: &str) -> bool {
    match proxy.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "true" | "1" | "yes"
        ),
        Some(Value::Number(value)) => value.as_f64().is_some_and(|n| n != 0.0),
        _ => false,
    }
}

const DETAIL_PATHS: [(&str, &[&str]); 19] = [
    ("cipher", &["cipher"]),
    ("flow", &["flow"]),
    ("client-fingerprint", &["client-fingerprint"]),
    ("alpn", &["alpn"]),
    ("skip-cert-verify", &["skip-cert-verify"]),
    ("ws-path", &["ws-opts", "path"]),
    ("ws-host", &["ws-opts", "headers", "Host"]),
    ("grpc-service-name", &["grpc-opts", "grpc-service-name"]),
    ("h2-path", &["h2-opts", "path"]),
    ("http-path", &["http-opts", "path"]),
    ("plugin", &["plugin"]),
    ("obfs", &["obfs"]),
    ("protocol", &["protocol"]),
    ("up", &["up"]),
    ("down", &["down"]),
    ("ports", &["ports"]),
    ("congestion-controller", &["congestion-controller"]),
    ("udp-relay-mode", &["udp-relay-mode"]),
    ("version", &["version"]),
];

fn detail_rows(proxy: &Proxy) -> Vec<Value> {
    let mut rows = Vec::new();
    for (key, path) in DETAIL_PATHS {
        if path.is_empty() {
            continue;
        }
        let Some(value) = dig(proxy, path) else {
            continue;
        };
        let formatted = format_detail(value);
        if formatted.is_empty() {
            continue;
        }
        rows.push(
            Map::from_iter([
                ("k".into(), Value::String(key.into())),
                ("v".into(), Value::String(formatted)),
            ])
            .into(),
        );
    }
    rows
}

fn dig<'a>(proxy: &'a Proxy, path: &[&str]) -> Option<&'a Value> {
    let mut current = proxy.get(path[0])?;
    for key in &path[1..] {
        current = current.as_object()?.get(*key)?;
    }
    Some(current)
}

fn format_detail(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Array(items) => items
            .iter()
            .map(format_detail)
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(_) => String::new(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                int.to_string()
            } else if let Some(float) = number.as_f64() {
                if float.fract() == 0.0 {
                    (float as i64).to_string()
                } else {
                    let raw = format!("{float:.6}");
                    raw.trim_end_matches('0').trim_end_matches('.').to_string()
                }
            } else {
                number.to_string()
            }
        }
        Value::String(text) => text.trim().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn summarises_tls_and_details() {
        let proxy = json!({
            "name": "n", "type": "vless", "server": "a.example", "port": 443,
            "tls": true, "servername": "s.example", "network": "ws",
            "ws-opts": {"path": "/x", "headers": {"Host": "h"}}
        });
        let node = summarize_proxy(proxy.as_object().unwrap());
        assert_eq!(node["tls"], Value::Bool(true));
        assert_eq!(node["sni"], "s.example");
        assert_eq!(node["network"], "ws");
        assert_eq!(node["speed"], Value::from(0.0));
        assert_eq!(node["details"].as_array().unwrap().len(), 2);
        assert_eq!(node["port"], "443");
    }

    #[test]
    fn decodes_raw_config_and_normalises_port() {
        let node = json!({
            "name": "n1",
            "rawConfig": {"type": "vless", "server": "example.com", "port": "443", "uuid": "x"},
            "rawLink": "vless://secret@example.com:443"
        });
        let proxy = decode_proxy(&node).expect("proxy");
        assert_eq!(proxy.get("port").unwrap().as_i64(), Some(443));
        assert_eq!(proxy.get("name").unwrap().as_str(), Some("probe"));
        assert_eq!(proxy.get("type").unwrap().as_str(), Some("vless"));
    }

    #[test]
    fn rejects_bad_endpoint() {
        let node = json!({"rawConfig": {"type": "ss", "server": "", "port": 0}});
        assert_eq!(
            decode_proxy(&node).unwrap_err(),
            DecodeError::InvalidEndpoint
        );
    }

    #[test]
    fn redacts_credentials() {
        let node = json!({"name": "n", "rawLink": "vless://secret@host:443", "rawConfig": {"uuid": "secret"}});
        let masked = redact(&node);
        assert_eq!(masked["rawLink"], "[redacted]");
        // The whole config is masked, not just credential fields inside it.
        assert_eq!(masked["rawConfig"], "[redacted]");
    }
}
