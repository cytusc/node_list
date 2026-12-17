//! Batched Xray / Mihomo kernel management.
//!
//! The legacy design started one Xray or Mihomo process per node. On a 2 GB
//! host that is the dominant memory cost (~50-80 MB per Go runtime). Here one
//! process carries a whole batch: every node gets its own loopback port, its
//! own inbound/sidecar entry, and an exact route to its own outbound.
//!
//! Isolation is preserved because each port is bound to 127.0.0.1, the batch
//! lives for one probing round, and a batch failure is bisected down to the
//! offending node rather than poisoning its neighbours.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::process::{Child, Command};

use crate::domain::Proxy;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Xray,
    Mihomo,
}

impl Engine {
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Xray => "xray",
            Engine::Mihomo => "mihomo",
        }
    }
}

#[derive(Clone)]
pub struct BatchItem {
    pub identity: String,
    pub proxy: Proxy,
}

#[derive(Debug)]
pub enum StartError {
    /// The kernel rejected the generated configuration.
    Config(String),
    /// The kernel binary is missing or died for a non-config reason.
    Spawn(String),
}

pub struct Batch {
    pub engine: Engine,
    pub items: Vec<BatchItem>,
    pub ports: Vec<u16>,
    child: Option<Child>,
    dir: PathBuf,
    log_path: PathBuf,
    auth: Option<String>,
}

fn text(proxy: &Proxy, key: &str) -> String {
    match proxy.get(key) {
        Some(Value::String(value)) => value.clone(),
        Some(Value::Number(value)) => value.to_string(),
        Some(Value::Bool(value)) => value.to_string(),
        _ => String::new(),
    }
}

fn number(proxy: &Proxy, key: &str) -> Option<i64> {
    match proxy.get(key) {
        Some(Value::Number(value)) => value.as_i64(),
        Some(Value::String(value)) => value.trim().parse().ok(),
        _ => None,
    }
}

fn flag(proxy: &Proxy, key: &str) -> bool {
    match proxy.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => value == "true" || value == "1",
        _ => false,
    }
}

fn strings(proxy: &Proxy, key: &str) -> Vec<String> {
    match proxy.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        Some(Value::String(value)) if !value.is_empty() => value
            .split(',')
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Conservative routing: an unmodelled connection option goes to Mihomo
/// instead of being silently dropped, matching `liveness.XrayOutbound`.
pub fn xray_supported(proxy: &Proxy) -> bool {
    let kind = text(proxy, "type");
    let specific: &[&str] = match kind.as_str() {
        "vless" => &["uuid", "flow"],
        "vmess" => &["uuid", "cipher", "alterId"],
        "trojan" => &["password"],
        "ss" => &["cipher", "password"],
        "http" | "socks5" => &["username", "password"],
        _ => return false,
    };
    let allowed: &[&str] = &[
        "name",
        "type",
        "server",
        "port",
        "udp",
        "tls",
        "servername",
        "sni",
        "alpn",
        "client-fingerprint",
        "network",
        "ws-opts",
        "grpc-opts",
        "reality-opts",
    ];
    if proxy
        .keys()
        .any(|key| !allowed.contains(&key.as_str()) && !specific.contains(&key.as_str()))
    {
        // skip-cert-verify, tfo/tcp-fast-open, h2/xhttp options, plugins, etc.
        return false;
    }
    if text(proxy, "network").as_str() != ""
        && !matches!(text(proxy, "network").as_str(), "tcp" | "ws" | "grpc")
    {
        return false;
    }
    if let Some(reality) = proxy.get("reality-opts").and_then(Value::as_object) {
        if kind != "vless" || reality.is_empty() {
            return false;
        }
        if text(proxy, "network") == "ws" || text(proxy, "client-fingerprint").is_empty() {
            return false;
        }
        if reality
            .keys()
            .any(|key| !matches!(key.as_str(), "public-key" | "short-id"))
        {
            return false;
        }
    }
    // Xray only speaks Shadowsocks AEAD / 2022 ciphers. Legacy stream ciphers
    // (aes-256-cfb, rc4-md5, ...) are valid in the registry and in Mihomo, but
    // one of them makes `xray -test` reject a whole 300-node batch and forces
    // a costly recursive bisection.
    if kind == "ss" {
        let cipher = text(proxy, "cipher");
        let modern = matches!(
            cipher.as_str(),
            "aes-128-gcm" | "aes-256-gcm" | "chacha20-poly1305" | "chacha20-ietf-poly1305" | "none"
        ) || cipher.starts_with("2022-blake3-");
        if !modern {
            return false;
        }
    }
    let tls = flag(proxy, "tls") || kind == "trojan";
    if kind == "vless" && !tls && proxy.get("reality-opts").is_none() {
        return false;
    }
    if !tls && proxy.get("reality-opts").is_none() {
        for key in ["servername", "sni", "alpn", "client-fingerprint"] {
            if proxy.contains_key(key) {
                return false;
            }
        }
    }
    true
}

fn stream_settings(proxy: &Proxy) -> Value {
    let mut stream = Map::new();
    let network = text(proxy, "network");
    let network = if network.is_empty() {
        "tcp"
    } else {
        network.as_str()
    };
    stream.insert("network".into(), Value::String(network.to_string()));

    if network == "ws" {
        let opts = proxy.get("ws-opts").and_then(Value::as_object);
        let mut ws = Map::new();
        if let Some(path) = opts.and_then(|o| o.get("path")).and_then(Value::as_str) {
            ws.insert("path".into(), Value::String(path.to_string()));
        }
        if let Some(headers) = opts
            .and_then(|o| o.get("headers"))
            .and_then(Value::as_object)
        {
            let host = headers
                .get("Host")
                .or_else(|| headers.get("host"))
                .and_then(Value::as_str);
            if let Some(host) = host {
                ws.insert("headers".into(), json!({"Host": host}));
            }
        }
        stream.insert("wsSettings".into(), Value::Object(ws));
    } else if network == "grpc" {
        let service = proxy
            .get("grpc-opts")
            .and_then(Value::as_object)
            .and_then(|o| o.get("grpc-service-name"))
            .and_then(Value::as_str)
            .unwrap_or("");
        stream.insert("grpcSettings".into(), json!({"serviceName": service}));
    } else if network == "h2" {
        let mut http = Map::new();
        if let Some(path) = proxy
            .get("h2-opts")
            .and_then(Value::as_object)
            .and_then(|o| o.get("path"))
            .and_then(Value::as_str)
        {
            http.insert("path".into(), Value::String(path.to_string()));
        }
        if let Some(host) = proxy
            .get("h2-opts")
            .and_then(Value::as_object)
            .and_then(|o| o.get("host"))
            .and_then(Value::as_str)
        {
            http.insert("host".into(), json!([host]));
        }
        stream.insert("httpSettings".into(), Value::Object(http));
    }

    let kind = text(proxy, "type");
    // Trojan/anyTLS are TLS-only transports: a plain one is rejected by Xray
    // unless the endpoint is private, so the transport implies TLS.
    let tls = flag(proxy, "tls") || matches!(kind.as_str(), "trojan" | "anytls");
    let reality = proxy.get("reality-opts").and_then(Value::as_object);
    if let Some(reality) = reality {
        let server_name = {
            let sni = text(proxy, "servername");
            if sni.is_empty() {
                text(proxy, "sni")
            } else {
                sni
            }
        };
        let mut settings = Map::new();
        settings.insert("serverName".into(), Value::String(server_name));
        settings.insert(
            "fingerprint".into(),
            Value::String({
                let fp = text(proxy, "client-fingerprint");
                if fp.is_empty() { "chrome".into() } else { fp }
            }),
        );
        if let Some(key) = reality.get("public-key").and_then(Value::as_str) {
            settings.insert("publicKey".into(), Value::String(key.to_string()));
        }
        if let Some(sid) = reality.get("short-id").and_then(Value::as_str) {
            settings.insert("shortId".into(), Value::String(sid.to_string()));
        }
        stream.insert("security".into(), Value::String("reality".into()));
        stream.insert("realitySettings".into(), Value::Object(settings));
    } else if tls {
        let mut settings = Map::new();
        let sni = {
            let value = text(proxy, "servername");
            if value.is_empty() {
                text(proxy, "sni")
            } else {
                value
            }
        };
        if !sni.is_empty() {
            settings.insert("serverName".into(), Value::String(sni));
        }
        let alpn = strings(proxy, "alpn");
        if !alpn.is_empty() {
            settings.insert("alpn".into(), json!(alpn));
        }
        // skip-cert-verify nodes never reach Xray (see xray_supported): Xray
        // 26 removed allowInsecure, so an insecure TLS node belongs to Mihomo.
        let fp = text(proxy, "client-fingerprint");
        if !fp.is_empty() {
            settings.insert("fingerprint".into(), Value::String(fp));
        }
        stream.insert("security".into(), Value::String("tls".into()));
        stream.insert("tlsSettings".into(), Value::Object(settings));
    }
    Value::Object(stream)
}

fn outbound(proxy: &Proxy) -> Result<Value, String> {
    let kind = text(proxy, "type");
    let server = text(proxy, "server");
    let port = number(proxy, "port").ok_or_else(|| "invalid_endpoint".to_string())?;
    if server.is_empty() || !(1..=65535).contains(&port) {
        return Err("invalid_endpoint".into());
    }
    let stream = stream_settings(proxy);
    let (protocol, settings) = match kind.as_str() {
        "vless" => {
            let uuid = text(proxy, "uuid");
            if uuid.is_empty() {
                return Err("missing_uuid".into());
            }
            let flow = text(proxy, "flow");
            (
                "vless",
                json!({"vnext": [{
                    "address": server,
                    "port": port,
                    "users": [{"id": uuid, "encryption": if flow.is_empty() { "none" } else { "none" }, "flow": flow}]
                }]}),
            )
        }
        "vmess" => {
            let uuid = text(proxy, "uuid");
            if uuid.is_empty() {
                return Err("missing_uuid".into());
            }
            let alter = number(proxy, "alterId").unwrap_or(0);
            let cipher = {
                let value = text(proxy, "cipher");
                if value.is_empty() {
                    "auto".to_string()
                } else {
                    value
                }
            };
            (
                "vmess",
                json!({"vnext": [{
                    "address": server,
                    "port": port,
                    "users": [{"id": uuid, "alterId": alter, "security": cipher}]
                }]}),
            )
        }
        "trojan" => {
            let password = text(proxy, "password");
            if password.is_empty() {
                return Err("missing_password".into());
            }
            (
                "trojan",
                json!({"servers": [{"address": server, "port": port, "password": password}]}),
            )
        }
        "ss" => {
            let method = text(proxy, "cipher");
            let password = text(proxy, "password");
            if method.is_empty() || password.is_empty() {
                return Err("missing_password".into());
            }
            (
                "shadowsocks",
                json!({"servers": [{"address": server, "port": port, "method": method, "password": password}]}),
            )
        }
        "socks5" => {
            let user = text(proxy, "username");
            let pass = text(proxy, "password");
            let users = if user.is_empty() {
                Value::Array(Vec::new())
            } else {
                json!([{"user": user, "pass": pass}])
            };
            (
                "socks",
                json!({"servers": [{"address": server, "port": port, "users": users}]}),
            )
        }
        "http" => {
            let user = text(proxy, "username");
            let pass = text(proxy, "password");
            let users = if user.is_empty() {
                Value::Array(Vec::new())
            } else {
                json!([{"user": user, "pass": pass}])
            };
            (
                "http",
                json!({"servers": [{"address": server, "port": port, "users": users}]}),
            )
        }
        other => return Err(format!("unsupported_{other}")),
    };
    Ok(json!({
        "tag": "o",
        "protocol": protocol,
        "settings": settings,
        "streamSettings": stream,
    }))
}

pub fn xray_config(items: &[BatchItem], ports: &[u16], auth: &str) -> Result<Value, String> {
    if items.len() != ports.len() {
        return Err("batch/port mismatch".into());
    }
    let mut inbounds = Vec::with_capacity(items.len());
    let mut outbounds = Vec::with_capacity(items.len() + 1);
    let mut rules = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let tag = format!("o-{index}");
        let mut node = outbound(&item.proxy)?;
        node["tag"] = Value::String(tag.clone());
        inbounds.push(json!({
            "tag": format!("n-{index}"),
            "listen": "127.0.0.1",
            "port": ports[index],
            "protocol": "http",
            "settings": {
                "accounts": [{"user": "probe", "pass": auth}],
                "allowTransparent": false
            }
        }));
        outbounds.push(node);
        rules.push(
            json!({"type": "field", "inboundTag": [format!("n-{index}")], "outboundTag": tag}),
        );
    }
    // A direct outbound must exist so Xray has a valid default and DNS traffic
    // never leaks through a random node.
    outbounds.push(json!({"tag": "direct", "protocol": "freedom"}));
    Ok(json!({
        "log": {"loglevel": "warning", "access": "none"},
        "inbounds": inbounds,
        "outbounds": outbounds,
        "routing": {"domainStrategy": "AsIs", "rules": rules},
        "policy": {"levels": {"0": {"handshake": 4, "connIdle": 30}}},
    }))
}

pub fn mihomo_config(items: &[BatchItem], ports: &[u16]) -> Result<String, String> {
    if items.len() != ports.len() {
        return Err("batch/port mismatch".into());
    }
    let mut proxies = Vec::with_capacity(items.len());
    let mut listeners = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let name = format!("node-{index}");
        let mut proxy = item.proxy.clone();
        proxy.insert("name".into(), Value::String(name.clone()));
        proxies.push(Value::Object(proxy));
        listeners.push(json!({
            "name": format!("listener-{index}"),
            "type": "mixed",
            "port": ports[index],
            "listen": "127.0.0.1",
            "proxy": name,
        }));
    }
    let config = json!({
        "mixed-port": 0,
        "port": 0,
        "socks-port": 0,
        "allow-lan": false,
        "mode": "rule",
        "log-level": "warning",
        "ipv6": false,
        "external-controller": "",
        "listeners": listeners,
        "proxies": proxies,
        "rules": ["MATCH,DIRECT"],
    });
    serde_yaml_ng::to_string(&config).map_err(|err| format!("yaml: {err}"))
}

fn binary(engine: Engine) -> String {
    match engine {
        Engine::Xray => crate::config::env("XRAY_BIN", "xray"),
        Engine::Mihomo => crate::config::env("MIHOMO_BIN", "mihomo"),
    }
}

impl Batch {
    /// Starts a batch. `base_port` must be reserved by the caller.
    pub async fn start(
        items: Vec<BatchItem>,
        base_port: u16,
        engine_hint: Option<Engine>,
    ) -> Result<Batch, StartError> {
        let engine = engine_hint.unwrap_or_else(|| {
            if items.iter().all(|item| xray_supported(&item.proxy)) {
                Engine::Xray
            } else {
                Engine::Mihomo
            }
        });
        let count = items.len();
        let ports: Vec<u16> = (0..count)
            .map(|index| base_port.saturating_add(index as u16))
            .collect();
        let auth = format!("{:016x}", rand::random::<u64>());
        let dir = std::env::temp_dir().join(format!(
            "node-explorer-kernel-{}-{}-{}",
            std::process::id(),
            engine.as_str(),
            base_port
        ));
        std::fs::create_dir_all(&dir).map_err(|err| StartError::Spawn(err.to_string()))?;
        let config_path = dir.join(if engine == Engine::Xray {
            "config.json"
        } else {
            "config.yaml"
        });
        let log_path = dir.join("kernel.log");

        let config_text = match engine {
            Engine::Xray => {
                let config = xray_config(&items, &ports, &auth).map_err(StartError::Config)?;
                serde_json::to_string_pretty(&config)
                    .map_err(|err| StartError::Config(err.to_string()))?
            }
            Engine::Mihomo => mihomo_config(&items, &ports).map_err(StartError::Config)?,
        };
        std::fs::write(&config_path, config_text)
            .map_err(|err| StartError::Spawn(err.to_string()))?;

        // Validate before spending memory on the process.
        if engine == Engine::Xray {
            let output = Command::new(binary(engine))
                .arg("-test")
                .arg("-config")
                .arg(&config_path)
                .output()
                .await
                .map_err(|err| StartError::Spawn(format!("spawn {}: {err}", binary(engine))))?;
            if !output.status.success() {
                let tail = String::from_utf8_lossy(&output.stderr);
                return Err(StartError::Config(format!(
                    "xray config rejected: {}",
                    tail.chars().take(400).collect::<String>()
                )));
            }
        }

        let log =
            std::fs::File::create(&log_path).map_err(|err| StartError::Spawn(err.to_string()))?;
        let log_err = log
            .try_clone()
            .map_err(|err| StartError::Spawn(err.to_string()))?;
        let mut command = Command::new(binary(engine));
        match engine {
            Engine::Xray => {
                command.arg("-config").arg(&config_path);
            }
            Engine::Mihomo => {
                command.arg("-f").arg(&config_path).arg("-d").arg(&dir);
            }
        }
        let mut child = command
            .env("GOMAXPROCS", "1")
            .env("GOMEMLIMIT", crate::config::env("KERNEL_MEMLIMIT", "64MiB"))
            .env("GOGC", "50")
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| StartError::Spawn(format!("spawn {}: {err}", binary(engine))))?;

        let deadline = Instant::now()
            + Duration::from_secs(
                crate::config::var("KERNEL_START_TIMEOUT_SECS")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(8),
            );
        let mut ready = false;
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let tail = std::fs::read_to_string(&log_path).unwrap_or_default();
                let message = format!(
                    "{} exited ({status}): {}",
                    engine.as_str(),
                    tail.chars()
                        .rev()
                        .take(400)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect::<String>()
                );
                return Err(
                    if engine == Engine::Xray
                        || message.contains("Parse config error")
                        || message.contains("unset fields")
                    {
                        StartError::Config(message)
                    } else {
                        StartError::Spawn(message)
                    },
                );
            }
            let mut all = true;
            for port in &ports {
                if tokio::net::TcpStream::connect(("127.0.0.1", *port))
                    .await
                    .is_err()
                {
                    all = false;
                    break;
                }
            }
            if all {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if !ready {
            return Err(StartError::Spawn("kernel did not open ports".into()));
        }

        Ok(Batch {
            engine,
            items,
            ports,
            child: Some(child),
            dir,
            log_path,
            auth: if engine == Engine::Xray {
                Some(auth)
            } else {
                None
            },
        })
    }

    pub fn proxy_url(&self, index: usize) -> Option<String> {
        let port = *self.ports.get(index)?;
        Some(match self.engine {
            Engine::Xray => format!(
                "http://probe:{}@127.0.0.1:{port}",
                self.auth.as_deref().unwrap_or("")
            ),
            Engine::Mihomo => format!("http://127.0.0.1:{port}"),
        })
    }

    pub fn log_tail(&self) -> String {
        std::fs::read_to_string(&self.log_path).unwrap_or_default()
    }

    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        self.kill();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Outcome of one proxy probe, classified like the Go engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeStatus {
    Reachable,
    Unreachable,
    ConfigError,
    Infrastructure,
}

#[derive(Clone, Debug)]
pub struct ProbeOutcome {
    pub status: ProbeStatus,
    pub target: String,
    pub latency_ms: u64,
    pub error: String,
}

pub fn targets() -> Vec<String> {
    crate::config::var("PROBE_TARGETS")
        .map(|raw| {
            raw.split(',')
                .map(|part| part.trim().to_string())
                .filter(|part| !part.is_empty())
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "https://www.gstatic.com/generate_204".into(),
                "https://cp.cloudflare.com/generate_204".into(),
                "http://www.gstatic.com/generate_204".into(),
            ]
        })
}

pub async fn build_client(proxy_url: &str, timeout: Duration) -> Result<reqwest::Client, String> {
    let proxy = reqwest::Proxy::all(proxy_url).map_err(|err| format!("proxy: {err}"))?;
    reqwest::Client::builder()
        .proxy(proxy)
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|err| format!("client: {err}"))
}

/// Probes one node through its dedicated loopback port.
pub async fn probe(proxy_url: &str, timeout: Duration) -> ProbeOutcome {
    let client = match build_client(proxy_url, timeout).await {
        Ok(client) => client,
        Err(error) => {
            return ProbeOutcome {
                status: ProbeStatus::Infrastructure,
                target: String::new(),
                latency_ms: 0,
                error,
            };
        }
    };
    let started = Instant::now();
    // The timeout is for the whole node, not for each fallback target. With
    // three targets and a per-request timeout, an unreachable node used to
    // consume 15 seconds and made a 2-hour full sweep impossible.
    match tokio::time::timeout(timeout, probe_targets(&client, started)).await {
        Ok(Some(outcome)) => outcome,
        Ok(None) | Err(_) => ProbeOutcome {
            status: ProbeStatus::Unreachable,
            target: String::new(),
            latency_ms: started.elapsed().as_millis() as u64,
            error: "target_unreachable".into(),
        },
    }
}

async fn probe_targets(client: &reqwest::Client, started: Instant) -> Option<ProbeOutcome> {
    for target in targets() {
        let result = client.get(&target).send().await;
        if let Ok(response) = result {
            let status = response.status();
            let latency = started.elapsed().as_millis() as u64;
            // Drain a bounded body so the connection can be reused/closed.
            let _ = response.bytes().await;
            if status.is_success() || status.is_redirection() {
                return Some(ProbeOutcome {
                    status: ProbeStatus::Reachable,
                    target,
                    latency_ms: latency,
                    error: String::new(),
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn proxy(kind: &str) -> Proxy {
        match json!({"type": kind, "server": "example.com", "port": 443, "uuid": "u", "password": "p", "cipher": "aes-256-gcm", "tls": true, "network": "ws", "ws-opts": {"path": "/ws", "headers": {"Host": "h.example.com"}}})
        {
            Value::Object(map) => map,
            _ => unreachable!(),
        }
    }

    #[test]
    fn legacy_shadowsocks_ciphers_route_to_mihomo() {
        let mut proxy = proxy("ss");
        proxy.remove("uuid");
        proxy.insert("cipher".into(), serde_json::json!("aes-256-cfb"));
        assert!(!xray_supported(&proxy));
        proxy.insert("cipher".into(), serde_json::json!("aes-256-gcm"));
        assert!(xray_supported(&proxy));
        proxy.insert(
            "cipher".into(),
            serde_json::json!("2022-blake3-aes-256-gcm"),
        );
        assert!(xray_supported(&proxy));
    }

    #[test]
    fn xray_config_has_one_inbound_and_route_per_node() {
        let items = vec![
            BatchItem {
                identity: "a".into(),
                proxy: proxy("vless"),
            },
            BatchItem {
                identity: "b".into(),
                proxy: proxy("trojan"),
            },
        ];
        let config = xray_config(&items, &[21000, 21001], "token").expect("config");
        assert_eq!(config["inbounds"].as_array().unwrap().len(), 2);
        assert_eq!(config["outbounds"].as_array().unwrap().len(), 3);
        assert_eq!(config["routing"]["rules"].as_array().unwrap().len(), 2);
        assert_eq!(
            config["inbounds"][0]["settings"]["accounts"][0]["pass"],
            "token"
        );
        assert_eq!(config["outbounds"][0]["streamSettings"]["security"], "tls");
        assert_eq!(
            config["outbounds"][0]["streamSettings"]["wsSettings"]["path"],
            "/ws"
        );
        assert_eq!(config["outbounds"][2]["protocol"], "freedom");
    }

    #[test]
    fn rejects_unsupported_protocol_for_xray() {
        let items = vec![BatchItem {
            identity: "a".into(),
            proxy: proxy("hysteria2"),
        }];
        assert!(xray_config(&items, &[21000], "t").is_err());
        assert!(!xray_supported(&proxy("hysteria2")));
    }

    #[test]
    fn mihomo_config_binds_each_listener_to_its_proxy() {
        let items = vec![
            BatchItem {
                identity: "a".into(),
                proxy: proxy("vless"),
            },
            BatchItem {
                identity: "b".into(),
                proxy: proxy("hysteria2"),
            },
        ];
        let yaml = mihomo_config(&items, &[24000, 24001]).expect("yaml");
        assert!(yaml.contains("node-0"));
        assert!(yaml.contains("node-1"));
        assert!(yaml.contains("port: 24000"));
        assert!(yaml.contains("proxy: node-0"));
        assert!(yaml.contains("MATCH,DIRECT"));
    }
}
