//! Legacy share-link decoder.
//!
//! This is a compatibility path only: new nodes always carry `rawConfig`
//! produced by the locked Sub-Store converter. It covers the schemes that
//! upstream sources actually publish and returns a *fixed* diagnostic code for
//! anything it cannot express, never echoing credentials.

use super::Proxy;
use base64::Engine;
use serde_json::{Map, Value};
use url::Url;

pub fn parse(link: &str) -> Result<Proxy, &'static str> {
    let link = link.trim();
    let (scheme, rest) = link.split_once("://").ok_or("invalid")?;
    match scheme.to_ascii_lowercase().as_str() {
        "vless" => parse_vless(rest),
        "vmess" => parse_vmess(rest),
        "trojan" => parse_trojan(rest),
        "ss" => parse_ss(rest),
        "hysteria2" | "hy2" => parse_hysteria2(rest),
        "hysteria" => parse_hysteria(rest),
        "tuic" => parse_tuic(rest),
        "anytls" => parse_anytls(rest),
        "http" | "https" => parse_http(rest, scheme.eq_ignore_ascii_case("https")),
        "socks5" | "socks" => parse_socks(rest),
        "ssr" => Err("ssr"),
        _ => Err("protocol"),
    }
}

fn split_fragment(raw: &str) -> (&str, String) {
    match raw.split_once('#') {
        Some((head, tail)) => (
            head,
            percent_encoding::percent_decode_str(tail)
                .decode_utf8_lossy()
                .to_string(),
        ),
        None => (raw, String::new()),
    }
}

fn parse_url(scheme: &str, rest: &str) -> Result<Url, &'static str> {
    let (head, _) = split_fragment(rest);
    Url::parse(&format!("{scheme}://{head}")).map_err(|_| "invalid")
}

fn host_port(url: &Url) -> Result<(String, i64), &'static str> {
    let host = url.host_str().ok_or("endpoint")?.to_string();
    let port = url.port().ok_or("endpoint")? as i64;
    Ok((host, port))
}

fn push_base(proxy: &mut Proxy, kind: &str, host: String, port: i64, name: String) {
    proxy.insert("name".into(), Value::String(name));
    proxy.insert("type".into(), Value::String(kind.to_string()));
    proxy.insert("server".into(), Value::String(host));
    proxy.insert("port".into(), Value::Number(port.into()));
    proxy.insert("udp".into(), Value::Bool(true));
}

fn query(url: &Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.into_owned())
}

fn opt(proxy: &mut Proxy, key: &str, value: Option<String>) {
    if let Some(value) = value {
        if !value.is_empty() {
            proxy.insert(key.to_string(), Value::String(value));
        }
    }
}

fn flag(url: &Url, key: &str) -> bool {
    query(url, key)
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn parse_vless(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("vless", rest)?;
    let (host, port) = host_port(&url)?;
    let uuid = percent_encoding::percent_decode_str(url.username())
        .decode_utf8_lossy()
        .to_string();
    if uuid.is_empty() {
        return Err("missing_uuid");
    }
    let mut p = Proxy::new();
    push_base(&mut p, "vless", host, port, fragment_name(&url));
    opt(&mut p, "uuid", Some(uuid));
    opt(&mut p, "flow", query(&url, "flow"));
    let security = query(&url, "security").unwrap_or_default();
    let network = query(&url, "type").unwrap_or_else(|| "tcp".into());
    let tls = matches!(
        security.to_ascii_lowercase().as_str(),
        "tls" | "reality" | "xtls"
    );
    p.insert("tls".into(), Value::Bool(tls));
    if security.eq_ignore_ascii_case("reality") {
        let public = query(&url, "pbk").ok_or("reality_options")?;
        let mut reality = Map::new();
        reality.insert("public-key".into(), Value::String(public));
        opt(&mut reality, "short-id", query(&url, "sid"));
        p.insert("reality-opts".into(), Value::Object(reality));
        opt(&mut p, "client-fingerprint", query(&url, "fp"));
    } else if tls {
        opt(
            &mut p,
            "servername",
            query(&url, "sni").or_else(|| query(&url, "host")),
        );
        opt(&mut p, "client-fingerprint", query(&url, "fp"));
        opt(&mut p, "alpn", query(&url, "alpn"));
    }
    match network.as_str() {
        "tcp" | "" => {
            p.insert("network".into(), Value::String("tcp".into()));
        }
        "ws" => {
            p.insert("network".into(), Value::String("ws".into()));
            let mut ws = Map::new();
            opt(&mut ws, "path", query(&url, "path"));
            if let Some(host_header) = query(&url, "host") {
                let mut headers = Map::new();
                headers.insert("Host".into(), Value::String(host_header));
                ws.insert("headers".into(), Value::Object(headers));
            }
            p.insert("ws-opts".into(), Value::Object(ws));
        }
        "grpc" => {
            p.insert("network".into(), Value::String("grpc".into()));
            let mut grpc = Map::new();
            opt(
                &mut grpc,
                "grpc-service-name",
                query(&url, "serviceName").or_else(|| query(&url, "servicename")),
            );
            p.insert("grpc-opts".into(), Value::Object(grpc));
        }
        "xhttp" | "splithttp" => {
            p.insert("network".into(), Value::String("xhttp".into()));
            let mut xhttp = Map::new();
            opt(&mut xhttp, "path", query(&url, "path"));
            opt(&mut xhttp, "host", query(&url, "host"));
            opt(&mut xhttp, "mode", query(&url, "mode"));
            p.insert("xhttp-opts".into(), Value::Object(xhttp));
        }
        _ => return Err("transport"),
    }
    Ok(p)
}

fn fragment_name(url: &Url) -> String {
    let name = url.fragment().unwrap_or("");
    if name.is_empty() {
        "node".to_string()
    } else {
        name.to_string()
    }
}

fn parse_vmess(rest: &str) -> Result<Proxy, &'static str> {
    let (head, name) = split_fragment(rest);
    let decoded = decode_base64(head).ok_or("invalid")?;
    let value: Value = serde_json::from_str(&decoded).map_err(|_| "invalid")?;
    let object = value.as_object().ok_or("invalid")?;
    let server = object.get("add").and_then(Value::as_str).unwrap_or("");
    if server.is_empty() {
        return Err("endpoint");
    }
    let port = match object.get("port") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
    .ok_or("endpoint")?;
    let uuid = object.get("id").and_then(Value::as_str).unwrap_or("");
    if uuid.is_empty() {
        return Err("missing_uuid");
    }
    let mut p = Proxy::new();
    push_base(
        &mut p,
        "vmess",
        server.to_string(),
        port,
        if name.is_empty() { "node".into() } else { name },
    );
    opt(&mut p, "uuid", Some(uuid.to_string()));
    opt(
        &mut p,
        "cipher",
        object
            .get("scy")
            .and_then(Value::as_str)
            .or_else(|| object.get("security").and_then(Value::as_str))
            .map(str::to_string),
    );
    if let Some(alter) = object.get("aid").and_then(Value::as_i64) {
        p.insert("alterId".into(), Value::Number(alter.into()));
    }
    let tls = object
        .get("tls")
        .and_then(Value::as_str)
        .is_some_and(|v| v.eq_ignore_ascii_case("tls"));
    p.insert("tls".into(), Value::Bool(tls));
    opt(
        &mut p,
        "servername",
        object
            .get("sni")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    opt(
        &mut p,
        "alpn",
        object
            .get("alpn")
            .and_then(Value::as_str)
            .map(str::to_string),
    );
    let net = object.get("net").and_then(Value::as_str).unwrap_or("tcp");
    p.insert("network".into(), Value::String(net.to_string()));
    if net == "ws" {
        let mut ws = Map::new();
        opt(
            &mut ws,
            "path",
            object
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_string),
        );
        if let Some(host) = object.get("host").and_then(Value::as_str) {
            if !host.is_empty() {
                let mut headers = Map::new();
                headers.insert("Host".into(), Value::String(host.to_string()));
                ws.insert("headers".into(), Value::Object(headers));
            }
        }
        p.insert("ws-opts".into(), Value::Object(ws));
    }
    if object
        .get("allowInsecure")
        .and_then(Value::as_bool)
        .is_some_and(|v| v)
    {
        p.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Ok(p)
}

fn parse_trojan(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("trojan", rest)?;
    let (host, port) = host_port(&url)?;
    let password = percent_encoding::percent_decode_str(url.username())
        .decode_utf8_lossy()
        .to_string();
    if password.is_empty() {
        return Err("missing_password");
    }
    let mut p = Proxy::new();
    push_base(&mut p, "trojan", host, port, fragment_name(&url));
    opt(&mut p, "password", Some(password));
    opt(
        &mut p,
        "servername",
        query(&url, "sni").or_else(|| query(&url, "peer")),
    );
    opt(&mut p, "alpn", query(&url, "alpn"));
    opt(&mut p, "client-fingerprint", query(&url, "fp"));
    let network = query(&url, "type").unwrap_or_else(|| "tcp".into());
    p.insert("network".into(), Value::String(network.clone()));
    if network == "ws" {
        let mut ws = Map::new();
        opt(&mut ws, "path", query(&url, "path"));
        if let Some(host_header) = query(&url, "host") {
            let mut headers = Map::new();
            headers.insert("Host".into(), Value::String(host_header));
            ws.insert("headers".into(), Value::Object(headers));
        }
        p.insert("ws-opts".into(), Value::Object(ws));
    }
    if flag(&url, "allowInsecure") || flag(&url, "insecure") {
        p.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Ok(p)
}

fn parse_ss(rest: &str) -> Result<Proxy, &'static str> {
    let (head, name) = split_fragment(rest);
    if head.contains("plugin=") {
        return Err("plugin");
    }
    let (userinfo, endpoint) = match head.rsplit_once('@') {
        Some(parts) => parts,
        None => {
            // Legacy form: ss://base64(method:password@host:port)
            let decoded = decode_base64(head).ok_or("invalid")?;
            let (userinfo, endpoint) = decoded.rsplit_once('@').ok_or("endpoint")?;
            return build_ss(userinfo, endpoint, name);
        }
    };
    let decoded = match decode_base64(userinfo) {
        Some(value) => value,
        None => percent_encoding::percent_decode_str(userinfo)
            .decode_utf8_lossy()
            .to_string(),
    };
    build_ss(&decoded, endpoint, name)
}

fn build_ss(userinfo: &str, endpoint: &str, name: String) -> Result<Proxy, &'static str> {
    let (method, password) = userinfo.split_once(':').ok_or("missing_password")?;
    if method.is_empty() || password.is_empty() {
        return Err("missing_password");
    }
    let endpoint = endpoint.split('/').next().unwrap_or(endpoint);
    let (host, port) = split_host_port(endpoint).ok_or("endpoint")?;
    let mut p = Proxy::new();
    push_base(
        &mut p,
        "ss",
        host,
        port,
        if name.is_empty() { "node".into() } else { name },
    );
    p.insert("cipher".into(), Value::String(method.to_string()));
    p.insert("password".into(), Value::String(password.to_string()));
    Ok(p)
}

fn split_host_port(endpoint: &str) -> Option<(String, i64)> {
    if let Some(stripped) = endpoint.strip_prefix('[') {
        let (host, tail) = stripped.split_once(']')?;
        let port = tail.strip_prefix(':')?.parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = endpoint.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

fn parse_hysteria2(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("hysteria2", rest)?;
    let (host, port) = host_port(&url)?;
    let password = percent_encoding::percent_decode_str(url.username())
        .decode_utf8_lossy()
        .to_string();
    let mut p = Proxy::new();
    push_base(&mut p, "hysteria2", host, port, fragment_name(&url));
    opt(&mut p, "password", Some(password));
    opt(&mut p, "sni", query(&url, "sni"));
    opt(&mut p, "obfs", query(&url, "obfs"));
    opt(&mut p, "obfs-password", query(&url, "obfs-password"));
    opt(&mut p, "alpn", query(&url, "alpn"));
    if flag(&url, "insecure") {
        p.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Ok(p)
}

fn parse_hysteria(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("hysteria", rest)?;
    let (host, port) = host_port(&url)?;
    let mut p = Proxy::new();
    push_base(&mut p, "hysteria", host, port, fragment_name(&url));
    opt(&mut p, "auth-str", query(&url, "auth"));
    opt(
        &mut p,
        "sni",
        query(&url, "peer").or_else(|| query(&url, "sni")),
    );
    opt(&mut p, "obfs", query(&url, "obfs"));
    if flag(&url, "insecure") {
        p.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Ok(p)
}

fn parse_tuic(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("tuic", rest)?;
    let (host, port) = host_port(&url)?;
    let uuid = url.username().to_string();
    if uuid.is_empty() {
        return Err("missing_uuid");
    }
    let password = url.password().unwrap_or("").to_string();
    let mut p = Proxy::new();
    push_base(&mut p, "tuic", host, port, fragment_name(&url));
    opt(&mut p, "uuid", Some(uuid));
    opt(&mut p, "password", Some(password));
    opt(&mut p, "sni", query(&url, "sni"));
    opt(&mut p, "alpn", query(&url, "alpn"));
    opt(
        &mut p,
        "congestion-controller",
        query(&url, "congestion_control"),
    );
    opt(&mut p, "udp-relay-mode", query(&url, "udp_relay_mode"));
    if flag(&url, "allow_insecure") || flag(&url, "insecure") {
        p.insert("skip-cert-verify".into(), Value::Bool(true));
    }
    Ok(p)
}

fn parse_anytls(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("anytls", rest)?;
    let (host, port) = host_port(&url)?;
    let password = percent_encoding::percent_decode_str(url.username())
        .decode_utf8_lossy()
        .to_string();
    let mut p = Proxy::new();
    push_base(&mut p, "anytls", host, port, fragment_name(&url));
    opt(&mut p, "password", Some(password));
    opt(&mut p, "sni", query(&url, "sni"));
    Ok(p)
}

fn parse_http(rest: &str, tls: bool) -> Result<Proxy, &'static str> {
    let url = parse_url(if tls { "https" } else { "http" }, rest)?;
    let (host, port) = host_port(&url)?;
    let mut p = Proxy::new();
    push_base(&mut p, "http", host, port, fragment_name(&url));
    if !url.username().is_empty() {
        opt(&mut p, "username", Some(url.username().to_string()));
        opt(&mut p, "password", url.password().map(str::to_string));
    }
    p.insert("tls".into(), Value::Bool(tls));
    Ok(p)
}

fn parse_socks(rest: &str) -> Result<Proxy, &'static str> {
    let url = parse_url("socks5", rest)?;
    let (host, port) = host_port(&url)?;
    let mut p = Proxy::new();
    push_base(&mut p, "socks5", host, port, fragment_name(&url));
    if !url.username().is_empty() {
        opt(&mut p, "username", Some(url.username().to_string()));
        opt(&mut p, "password", url.password().map(str::to_string));
    }
    Ok(p)
}

fn decode_base64(raw: &str) -> Option<String> {
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let padded = match compact.len() % 4 {
        2 => format!("{compact}=="),
        3 => format!("{compact}="),
        _ => compact,
    };
    for engine in [
        base64::engine::general_purpose::STANDARD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(bytes) = engine.decode(&padded) {
            if let Ok(text) = String::from_utf8(bytes) {
                return Some(text);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vless_tls() {
        let p = parse(
            "vless://uuid-1@example.com:443?security=tls&type=ws&path=%2Fws&sni=a.example.com#n1",
        )
        .expect("vless");
        assert_eq!(p["type"], "vless");
        assert_eq!(p["port"], 443);
        assert_eq!(p["tls"], true);
        assert_eq!(p["network"], "ws");
        assert_eq!(p["ws-opts"]["path"], "/ws");
        assert_eq!(p["servername"], "a.example.com");
    }

    #[test]
    fn parses_ss_legacy_and_modern() {
        let modern = format!(
            "ss://{}@example.com:8388#node",
            base64::engine::general_purpose::STANDARD.encode("aes-256-gcm:pw")
        );
        let p = parse(&modern).expect("ss");
        assert_eq!(p["cipher"], "aes-256-gcm");
        assert_eq!(p["password"], "pw");

        let legacy = format!(
            "ss://{}#node",
            base64::engine::general_purpose::STANDARD.encode("aes-128-gcm:pw@example.com:8388")
        );
        let p = parse(&legacy).expect("ss legacy");
        assert_eq!(p["server"], "example.com");
        assert_eq!(p["port"], 8388);
    }

    #[test]
    fn rejects_plugin_and_unknown() {
        assert_eq!(
            parse("ss://YWVzLTI1Ni1nY206cHc@host:443/?plugin=obfs").unwrap_err(),
            "plugin"
        );
        assert_eq!(parse("wireguard://key@host:51820").unwrap_err(), "protocol");
    }

    #[test]
    fn does_not_leak_credentials_in_errors() {
        let err = parse("wireguard://%0Asecret@host:443").unwrap_err();
        assert!(!err.contains("secret"));
    }
}
