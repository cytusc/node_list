//! Offline strict-v2 converter. Keep the production bridge until differential testing.
use super::convert::{CONVERTER_VERSION, MAX_INPUT};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

mod links;
type Result<T> = std::result::Result<T, &'static str>;
const LOSS: &str = "unrepresentable";
fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn decode(text: &str) -> Result<String> {
    let bytes = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|e| e.decode(text).ok())
        .ok_or("invalid")?;
    String::from_utf8(bytes).map_err(|_| "invalid")
}
fn private(v: &Value) -> bool {
    match v {
        Value::Object(o) => o.iter().any(|(k, v)| k.starts_with('_') || private(v)),
        Value::Array(a) => a.iter().any(private),
        _ => false,
    }
}

fn js_numbers(v: &mut Value) {
    match v {
        Value::Number(_) => {
            if let Some(f) = v.as_f64() {
                if f.is_finite()
                    && f.fract() == 0.0
                    && (-9_007_199_254_740_991.0..=9_007_199_254_740_991.0).contains(&f)
                {
                    if f >= 0.0 {
                        *v = json!(f as u64);
                    } else {
                        *v = json!(f as i64);
                    }
                }
            }
        }
        Value::Array(a) => a.iter_mut().for_each(js_numbers),
        Value::Object(m) => m.values_mut().for_each(js_numbers),
        _ => {}
    }
}

pub(super) fn clean_value(mut c: Value) -> Value {
    if let Some(m) = c.as_object_mut() {
        m.retain(|k, _| !matches!(k.as_str(), "name" | "sub_tag"));
        if m.get("type") == Some(&json!("socks5")) {
            for k in ["username", "password"] {
                if m.get(k) == Some(&json!("")) {
                    m.remove(k);
                }
            }
        }
    }
    c
}

pub(super) fn strip_defaults(mut c: Value) -> Value {
    if let Some(m) = c.as_object_mut() {
        let remove: Vec<String> = m
            .iter()
            .filter(|(k, v)| {
                k.starts_with('_')
                    || (*k == "packet-encoding" && (*v == "" || *v == "xudp"))
                    || (*k == "skip-cert-verify" && **v == Value::Bool(false))
                    || (*k == "udp" && **v == Value::Bool(true))
            })
            .map(|(k, _)| k.clone())
            .collect();
        for k in remove {
            m.remove(&k);
        }
    }
    c
}

fn insert_default(m: &mut serde_json::Map<String, Value>, key: &str, value: Value) {
    if !m.contains_key(key) {
        m.insert(key.to_string(), value);
    }
}

fn missing_text(m: &serde_json::Map<String, Value>, key: &str) -> bool {
    m.get(key)
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
}

fn is_ip(host: &str) -> bool {
    host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().is_ok()
}

fn fallback_tls_servername(m: &mut serde_json::Map<String, Value>) {
    if !missing_text(m, "servername") {
        return;
    }
    if let Some(server) = m.get("server").and_then(Value::as_str) {
        if !is_ip(server) {
            m.insert("servername".into(), json!(server));
            return;
        }
    }
    if m.get("network").and_then(Value::as_str) == Some("ws") {
        if let Some(host) = m
            .get("ws-opts")
            .and_then(|v| v.get("headers"))
            .and_then(|v| v.get("Host"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            m.insert("servername".into(), json!(host));
        }
    }
}

fn endpoint(c: &Value) -> Result<()> {
    let required: &[&str] = match string(&c["type"]) {
        "http" | "socks5" | "hysteria" => &[],
        "ss" => &["cipher", "password"],
        "vmess" | "vless" => &["uuid"],
        "trojan" | "anytls" | "hysteria2" => &["password"],
        "tuic" => &["uuid", "password"],
        "snell" => &["psk"],
        "wireguard" => &["private-key", "public-key"],
        "ssh" if !string(&c["private-key"]).is_empty() => &["username"],
        "ssh" => &["username", "password"],
        _ => return Err("invalid"),
    };
    if required.iter().any(|k| string(&c[*k]).is_empty()) {
        return Err("incomplete");
    }
    let host = string(&c["server"]);
    if !host.is_empty() && host.trim().is_empty() {
        return Err(LOSS);
    }
    if host.is_empty() || host.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
        return Err("incomplete");
    }
    if let Some(p) = c["port"].as_str() {
        return Err(if p.parse::<u16>().is_ok_and(|p| p > 0) {
            LOSS
        } else {
            "incomplete"
        });
    }
    if !matches!(c["port"].as_u64(), Some(1..=65535)) {
        return Err("incomplete");
    }
    Ok(())
}

fn normalize_raw(raw: Value) -> Result<Value> {
    let mut c = clean_value(raw);
    js_numbers(&mut c);
    let m = c.as_object_mut().ok_or("invalid")?;
    let kind = m
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let tls = m.get("tls") == Some(&Value::Bool(true));
    let fallback = |m: &mut serde_json::Map<String, Value>, key: &str| {
        if missing_text(m, key) {
            if let Some(server) = m.get("server").cloned() {
                if server.as_str().is_some_and(|s| !is_ip(s)) {
                    m.insert(key.to_string(), server);
                }
            }
        }
    };
    match kind.as_str() {
        "http" | "socks5" => {
            insert_default(m, "udp", json!(true));
            if tls {
                fallback(m, "sni");
            }
        }
        "ss" => insert_default(m, "udp", json!(true)),
        "vmess" => {
            insert_default(m, "cipher", json!("auto"));
            insert_default(m, "udp", json!(true));
            insert_default(m, "network", json!("tcp"));
            insert_default(m, "alterId", json!(0));
            if tls {
                fallback_tls_servername(m);
            }
        }
        "vless" => {
            insert_default(m, "udp", json!(true));
            insert_default(m, "network", json!("tcp"));
            if tls {
                fallback_tls_servername(m);
            }
        }
        "trojan" => {
            insert_default(m, "udp", json!(true));
            insert_default(m, "network", json!("tcp"));
            fallback(m, "sni");
        }
        "hysteria" | "hysteria2" => {
            insert_default(m, "udp", json!(true));
            fallback(m, "sni");
        }
        "tuic" => {
            if m.contains_key("version") {
                return Err(LOSS);
            }
            insert_default(m, "udp", json!(true));
            fallback(m, "sni");
            insert_default(m, "alpn", json!(["h3"]));
            insert_default(m, "congestion-controller", json!("cubic"));
            insert_default(m, "udp-relay-mode", json!("native"));
            m.insert("version".into(), json!(5));
        }
        "anytls" => {
            insert_default(m, "udp", json!(true));
            fallback(m, "sni");
        }
        "snell" | "wireguard" | "ssh" => insert_default(m, "udp", json!(true)),
        _ => return Err("invalid"),
    }
    Ok(c)
}

fn finalize_uri(parsed: Value) -> Result<Value> {
    let mut c = clean_value(parsed);
    js_numbers(&mut c);
    if let Some(m) = c.as_object_mut() {
        let kind = m
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let tls = m.get("tls") == Some(&Value::Bool(true));
        let fallback = |m: &mut serde_json::Map<String, Value>, key: &str| {
            if missing_text(m, key) {
                if let Some(server) = m.get("server").cloned() {
                    if server.as_str().is_some_and(|s| !is_ip(s)) {
                        m.insert(key.to_string(), server);
                    }
                }
            }
        };
        match kind.as_str() {
            "vmess" => {
                insert_default(m, "cipher", json!("auto"));
                insert_default(m, "network", json!("tcp"));
                insert_default(m, "alterId", json!(0));
                if tls {
                    fallback_tls_servername(m);
                }
            }
            "vless" => {
                insert_default(m, "network", json!("tcp"));
                if tls {
                    fallback_tls_servername(m);
                }
            }
            "trojan" => {
                insert_default(m, "network", json!("tcp"));
                fallback(m, "sni");
            }
            "hysteria" | "hysteria2" | "anytls" => fallback(m, "sni"),
            "tuic" => {
                insert_default(m, "version", json!(5));
                insert_default(m, "alpn", json!(["h3"]));
                insert_default(m, "congestion-controller", json!("cubic"));
                insert_default(m, "udp-relay-mode", json!("native"));
                fallback(m, "sni");
            }
            _ => {}
        }
    }
    let c = strip_defaults(c);
    endpoint(&c)?;
    Ok(c)
}

// JS compares property names by UTF-16 code units. Arrays retain input order.
fn sort_keys(v: &mut Value) {
    match v {
        Value::Object(m) => {
            let mut entries: Vec<_> = std::mem::take(m).into_iter().collect();
            entries.sort_unstable_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
            m.extend(entries);
            m.values_mut().for_each(sort_keys)
        }
        Value::Array(a) => a.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

fn canonical_value(v: &Value) -> String {
    let mut copy = v.clone();
    sort_keys(&mut copy);
    copy.to_string()
}

fn check_strict(raw: &Value, full: &Value) -> Result<()> {
    let mut raw_clean = clean_value(raw.clone());
    js_numbers(&mut raw_clean);
    let object = raw_clean.as_object().ok_or("invalid")?;
    for (key, value) in object {
        let after = full.get(key).unwrap_or(&Value::Null);
        if canonical_value(value) != canonical_value(after) {
            return Err(LOSS);
        }
    }
    Ok(())
}

fn convert(index: usize, item: &Value) -> Result<Value> {
    let original = string(&item["rawLink"]);
    let raw = &item["rawConfig"];
    let generate = raw.as_object().is_some_and(|m| !m.is_empty());
    let (config, generated) = if generate {
        if private(raw) {
            return Err("unsupported");
        }
        let emit = normalize_raw(raw.clone())?;
        let mut full = emit.clone();
        if full["type"] == "vless" && full["reality-opts"].is_object() {
            if let Some(m) = full.as_object_mut() {
                if missing_text(m, "client-fingerprint") {
                    m.insert("client-fingerprint".into(), json!("chrome"));
                }
            }
        }
        check_strict(raw, &full)?;
        let config = strip_defaults(full);
        endpoint(&config)?;
        let link = links::generate(&emit, string(&raw["name"]))?;
        if config["type"] != "http" {
            let back = finalize_uri(links::parse(&link)?)?;
            if canonical_value(&config) != canonical_value(&back) {
                return Err(LOSS);
            }
        }
        (config, link)
    } else {
        (finalize_uri(links::parse(original)?)?, String::new())
    };
    let mut material = json!({"config":config});
    sort_keys(&mut material);
    let canonical = material.to_string();
    let fingerprint = hex::encode(
        Sha256::new()
            .chain_update(CONVERTER_VERSION)
            .chain_update([0])
            .chain_update(&canonical)
            .finalize(),
    );
    Ok(json!({
        "index": index, "fingerprint": fingerprint, "canonical": canonical, "config": config,
        "name": string(&item["name"]), "rawLink": if generate {""} else {original},
        "generatedLink": generated, "originalEvidence": original,
        "linkStatus": if generate {"generated_verified"} else {"original"},
        "conflict": generate && !original.is_empty()
    }))
}
fn subscription(text: &str) -> Result<Vec<Value>> {
    if text.len() > MAX_INPUT {
        return Err("input-limit");
    }
    #[derive(serde::Deserialize)]
    struct Document {
        proxies: Vec<Value>,
    }
    if let Ok(doc) = serde_yaml_ng::from_str::<Document>(text) {
        return Ok(doc
            .proxies
            .into_iter()
            .map(|raw| json!({"rawConfig":raw}))
            .collect());
    }
    let decoded;
    let mut lines: Vec<_> = text
        .trim()
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim().starts_with('#'))
        .collect();
    if lines.len() == 1 && !lines[0].contains("://") {
        decoded = decode(lines[0].trim())?;
        if !decoded.contains("://") {
            return Err("invalid");
        }
        lines = decoded.lines().filter(|l| !l.trim().is_empty()).collect();
    }
    Ok(lines.into_iter().map(|l| json!({"rawLink":l})).collect())
}
/// In-process equivalent of convertBatch. Transport limits belong to the caller.
pub fn convert_batch(request: &Value) -> Result<Value> {
    let parsed;
    let items = if request["items"].is_null() {
        parsed = subscription(request["text"].as_str().ok_or("input-limit")?)?;
        &parsed
    } else {
        request["items"].as_array().ok_or("input-limit")?
    };
    if items.len() > 20000 {
        return Err("input-limit");
    }
    let mut nodes = Vec::new();
    let mut rejected = Vec::new();
    for (index, item) in items.iter().enumerate() {
        match convert(index, item) {
            Ok(node) => nodes.push(node),
            Err(code) => rejected.push(json!({"index":index,"code":code})),
        }
    }
    Ok(json!({"version":CONVERTER_VERSION,"nodes":nodes,"rejected":rejected,"total":items.len()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingestion::convert::Conversion;

    #[test]
    fn generated_links_preserve_identity() {
        let items = json!([
            {"type":"ss","cipher":"aes-128-gcm","password":"pass"},
            {"type":"trojan","password":"pass"},
            {"type":"tuic","uuid":"11111111-1111-4111-8111-111111111111","password":"pass"}
        ]);
        for mut config in items.as_array().unwrap().iter().cloned() {
            config["server"] = json!("example.com");
            config["port"] = json!(443);
            let node = convert(0, &json!({"rawConfig":config})).unwrap();
            let back = convert(0, &json!({"rawLink":node["generatedLink"]})).unwrap();
            assert_eq!(node["fingerprint"], back["fingerprint"]);
        }
    }

    #[test]
    fn contract() {
        let input: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/converter/contract-input.json"
        ))
        .unwrap();
        let expected: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/converter/contract-expected.json"
        ))
        .unwrap();
        assert_eq!(input["version"], CONVERTER_VERSION);
        for case in input["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            let actual = convert_batch(&case["request"]).unwrap();
            let want = &expected["cases"][id];
            assert_eq!(actual["rejected"], want["rejected"], "{id}");
            for (i, n) in actual["nodes"].as_array().unwrap().iter().enumerate() {
                assert_eq!(n, &want["nodes"][i], "{id} node {i}");
            }
            assert_eq!(&actual, want, "{id}");
            if let Some(size) = case["chunkSize"].as_u64() {
                let items = case["request"]["items"].as_array().unwrap();
                let mut combined =
                    json!({"version":CONVERTER_VERSION,"nodes":[],"rejected":[],"total":0});
                let mut offset = 0;
                for chunk in items.chunks(size as usize) {
                    let part = convert_batch(&json!({"items":chunk})).unwrap();
                    for field in ["nodes", "rejected"] {
                        for mut row in part[field].as_array().unwrap().iter().cloned() {
                            row["index"] = json!(offset + row["index"].as_u64().unwrap());
                            combined[field].as_array_mut().unwrap().push(row);
                        }
                    }
                    offset += part["total"].as_u64().unwrap();
                }
                combined["total"] = json!(offset);
                assert_eq!(&combined, want, "{id} chunked");
            }
            serde_json::from_value::<Conversion>(actual).unwrap();
        }
        for constraint in input["constraints"].as_array().unwrap() {
            let n = constraint["count"].as_u64().unwrap() as usize;
            assert_eq!(
                convert_batch(&json!({"items":vec![Value::Null;n]})).unwrap_err(),
                constraint["expectedError"]
            );
        }
    }

    #[test]
    fn diff_snapshot() {
        let input: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/converter/diff-input.json"
        ))
        .unwrap();
        let expected: Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/converter/diff-expected.json"
        ))
        .unwrap();
        assert_eq!(input["version"], CONVERTER_VERSION);
        for case in input["cases"].as_array().unwrap() {
            let id = case["id"].as_str().unwrap();
            let actual = match convert_batch(&case["request"]) {
                Ok(value) => value,
                Err(code) => json!({"error": code}),
            };
            let want = &expected["cases"][id];
            assert_eq!(&actual, want, "{id}");
            if let Some(size) = case["chunkSize"].as_u64() {
                let items = case["request"]["items"].as_array().unwrap();
                let mut combined =
                    json!({"version":CONVERTER_VERSION,"nodes":[],"rejected":[],"total":0});
                let mut offset = 0;
                for chunk in items.chunks(size as usize) {
                    let part = convert_batch(&json!({"items":chunk})).unwrap();
                    for field in ["nodes", "rejected"] {
                        for mut row in part[field].as_array().unwrap().iter().cloned() {
                            row["index"] = json!(offset + row["index"].as_u64().unwrap());
                            combined[field].as_array_mut().unwrap().push(row);
                        }
                    }
                    offset += part["total"].as_u64().unwrap();
                }
                combined["total"] = json!(offset);
                assert_eq!(&combined, want, "{id} chunked");
            }
        }
    }
}
