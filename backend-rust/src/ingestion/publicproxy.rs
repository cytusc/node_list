//! Public proxy lists imported into the normal probe pipeline.
//!
//! An upstream claim is never observed connectivity, exit or classification:
//! these rows enter the registry unavailable and are verified by workers.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

#[derive(Clone, Copy)]
pub struct Definition {
    pub name: &'static str,
    pub url: &'static str,
    pub format: &'static str,
    pub protocol: &'static str,
}

pub const DEFINITIONS: [Definition; 5] = [
    Definition {
        name: "proxio-all",
        url: "https://raw.githubusercontent.com/proxio-io/proxy-list/main/all.json",
        format: "proxio",
        protocol: "",
    },
    Definition {
        name: "Jakee-http",
        url: "https://raw.githubusercontent.com/Jakee8718/Free-Proxies/main/proxy/http.txt",
        format: "http",
        protocol: "http",
    },
    Definition {
        name: "xyzs996-all",
        url: "https://raw.githubusercontent.com/xyzs996/free-proxy-health-list/main/proxies/all/data.json",
        format: "xyzs996",
        protocol: "",
    },
    Definition {
        name: "fmw86-socks5",
        url: "https://raw.githubusercontent.com/fmw86/free-proxy-pool/main/socks5_residential.txt",
        format: "lines",
        protocol: "socks5",
    },
    Definition {
        name: "fmw86-http",
        url: "https://raw.githubusercontent.com/fmw86/free-proxy-pool/main/http_residential.txt",
        format: "lines",
        protocol: "http",
    },
];

fn node(source: &str, host: &str, port: i64, protocol: &str, country: &str) -> Option<Value> {
    let kind = protocol.to_ascii_lowercase();
    let kind = match kind.as_str() {
        "http" | "https" => "http",
        "socks5" => "socks5",
        _ => return None,
    };
    let ip: std::net::IpAddr = host.parse().ok()?;
    if !(1..=65535).contains(&port) {
        return None;
    }
    let host = ip.to_string();
    let host_port = if ip.is_ipv6() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let name = format!("{source} {kind}://{host_port}");
    let mut config = Map::new();
    config.insert("name".into(), Value::String(name));
    config.insert("type".into(), Value::String(kind.into()));
    config.insert("server".into(), Value::String(host));
    config.insert("port".into(), Value::Number(port.into()));
    if !country.is_empty() {
        config.insert(
            "claimedCountry".into(),
            Value::String(country.to_ascii_uppercase()),
        );
    }
    Some(json!({"name": config["name"], "rawConfig": config}))
}

fn add(unique: &mut BTreeMap<String, Value>, source: &str, host: &str, port: i64, protocol: &str) {
    if let Some(item) = node(source, host, port, protocol, "") {
        let key = serde_json::to_string(item.get("rawConfig").unwrap_or(&Value::Null))
            .unwrap_or_default();
        unique.insert(key, item);
    }
}

pub fn parse(definition: Definition, raw: &[u8]) -> Result<Vec<Value>, String> {
    let mut unique = BTreeMap::new();
    match definition.format {
        "proxio" => {
            let data: Value = serde_json::from_slice(raw)
                .map_err(|_| format!("{} returned invalid JSON", definition.name))?;
            let count = data.get("count").and_then(Value::as_i64).unwrap_or(0);
            let proxies = data
                .get("proxies")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("{} returned no proxies", definition.name))?;
            if count != proxies.len() as i64 {
                return Err(format!(
                    "incomplete proxio list: {}/{}",
                    proxies.len(),
                    count
                ));
            }
            for proxy in proxies {
                let ip = proxy.get("ip").and_then(Value::as_str).unwrap_or("");
                let port = proxy.get("port").and_then(Value::as_i64).unwrap_or(0);
                if let Some(protocols) = proxy.get("protocols").and_then(Value::as_array) {
                    for protocol in protocols {
                        if let Some(protocol) = protocol.as_str() {
                            add(&mut unique, definition.name, ip, port, protocol);
                        }
                    }
                }
            }
        }
        "xyzs996" => {
            let data: Value = serde_json::from_slice(raw)
                .map_err(|_| format!("{} returned invalid JSON", definition.name))?;
            let Some(entries) = data.as_array() else {
                return Err(format!("{} returned invalid JSON", definition.name));
            };
            for proxy in entries {
                let host = proxy.get("host").and_then(Value::as_str).unwrap_or("");
                let port = proxy.get("port").and_then(Value::as_i64).unwrap_or(0);
                let protocol = proxy.get("protocol").and_then(Value::as_str).unwrap_or("");
                add(&mut unique, definition.name, host, port, protocol);
            }
        }
        "http" | "lines" => {
            let kind = if definition.protocol.is_empty() {
                "http"
            } else {
                definition.protocol
            };
            for line in String::from_utf8_lossy(raw).lines() {
                let line = line.trim();
                let Some((host, port)) = line.rsplit_once(':') else {
                    continue;
                };
                let Ok(port) = port.parse::<i64>() else {
                    continue;
                };
                add(&mut unique, definition.name, host, port, kind);
            }
        }
        _ => return Err(format!("unknown list format {:?}", definition.format)),
    }
    if unique.is_empty() {
        return Err(format!("{} returned no supported proxies", definition.name));
    }
    Ok(unique.into_values().collect())
}

pub async fn fetch(client: &reqwest::Client, definition: Definition) -> Result<Vec<Value>, String> {
    let response = client
        .get(definition.url)
        .header("User-Agent", "node-explorer")
        .send()
        .await
        .map_err(|err| format!("list request failed: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "list request failed: HTTP {}",
            response.status().as_u16()
        ));
    }
    let raw = response
        .bytes()
        .await
        .map_err(|err| format!("list read failed: {err}"))?;
    if raw.len() > 32 << 20 {
        return Err("list exceeds 32 MiB".into());
    }
    parse(definition, &raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_http_lines_and_rejects_socks4() {
        let def = Definition {
            name: "Jakee-http",
            url: "",
            format: "http",
            protocol: "http",
        };
        let items = parse(def, b"1.1.1.1:8080\n2.2.2.2:1080\nbad\n").expect("items");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "Jakee-http http://1.1.1.1:8080");
    }

    #[test]
    fn parses_xyzs996_and_drops_socks4() {
        let def = Definition {
            name: "xyzs996-all",
            url: "",
            format: "xyzs996",
            protocol: "",
        };
        let raw = br#"[{"host":"9.9.9.9","port":1080,"protocol":"socks5"},{"host":"8.8.8.8","port":1080,"protocol":"socks4"}]"#;
        let items = parse(def, raw).expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "xyzs996-all socks5://9.9.9.9:1080");
    }

    #[test]
    fn parses_fmw86_socks5_lines() {
        let def = Definition {
            name: "fmw86-socks5",
            url: "",
            format: "lines",
            protocol: "socks5",
        };
        let items = parse(def, b"5.6.7.8:1080\nbad\n9.10.11.12:1081\n").expect("items");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "fmw86-socks5 socks5://5.6.7.8:1080");
        assert_eq!(items[1]["name"], "fmw86-socks5 socks5://9.10.11.12:1081");
    }
}
