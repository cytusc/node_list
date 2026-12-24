use super::*;
use crate::domain::sharelink;
use percent_encoding::percent_decode_str;

fn unescape(s: &str) -> Result<String> {
    percent_decode_str(s)
        .decode_utf8()
        .map(|s| s.into_owned())
        .map_err(|_| "invalid")
}
fn escape(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char)
        } else {
            use std::fmt::Write;
            write!(&mut out, "%{b:02X}").unwrap()
        }
    }
    out
}
pub(super) fn parse(link: &str) -> Result<Value> {
    let u = Url::parse(link).map_err(|_| "invalid")?;
    let query = |key: &str| {
        u.query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    };
    let host = u.host_str().unwrap_or_default().trim_matches(['[', ']']);
    if matches!(u.scheme(), "http" | "https" | "socks" | "socks5") {
        let http = u.scheme().starts_with("http");
        if http && (u.query().is_some_and(|s| !s.is_empty()) || u.path() != "/") {
            return Err("invalid");
        }
        let mut c = json!({"type":if http{"http"}else{"socks5"},"server":host,"port":u.port_or_known_default().ok_or("invalid")?});
        if u.scheme() == "https" {
            c["tls"] = json!(true)
        }
        let mut user = unescape(u.username())?;
        let mut pass = unescape(u.password().unwrap_or_default())?;
        if !http && !user.is_empty() && u.password().is_none() {
            let auth = decode(&user)?;
            let (a, b) = auth.split_once(':').ok_or("invalid")?;
            user = a.into();
            pass = b.into();
        }
        if !user.is_empty() {
            c["username"] = json!(user)
        }
        if !pass.is_empty() {
            c["password"] = json!(pass)
        }
        return Ok(c);
    }
    let source = if u.scheme() == "ss" {
        link.split(['?', '#'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('/')
    } else {
        link
    };
    let mut c = Value::Object(sharelink::parse(source).map_err(|_| "invalid")?);
    match u.scheme() {
        "ss" => {
            if let Some(plugin) = query("plugin") {
                let mut parts = plugin.split(';');
                if parts.next() != Some("v2ray-plugin") {
                    return Err("unsupported");
                }
                c["plugin"] = json!("v2ray-plugin");
                let mut opts = json!({"mode":"websocket","tls":false,"skip-cert-verify":false});
                for part in parts {
                    match part.split_once('=') {
                        Some((k @ ("host" | "path" | "mode"), v)) => opts[k] = json!(v),
                        None if part == "tls" => opts["tls"] = json!(true),
                        _ => return Err(LOSS),
                    }
                }
                c["plugin-opts"] = opts;
            }
        }
        "vless" => {
            if let Some(sni) = query("sni") {
                c["servername"] = json!(sni)
            }
            if !c["reality-opts"].is_null() && c["client-fingerprint"].is_null() {
                c["client-fingerprint"] = json!("chrome");
            }
        }
        "vmess" => {
            if c["cipher"].is_null() {
                c["cipher"] = json!("auto");
            }
            if c["alterId"].is_null() {
                // The legacy decoder only reads numeric aid, while v2 links use strings.
                let payload = link
                    .split_once("://")
                    .ok_or("invalid")?
                    .1
                    .split('#')
                    .next()
                    .unwrap_or_default();
                let v: Value = serde_json::from_str(&decode(payload)?).map_err(|_| "invalid")?;
                c["alterId"] = json!(string(&v["aid"]).parse::<u32>().unwrap_or(0));
            }
            if c["network"] == "ws" && c["ws-opts"]["headers"].is_null() {
                c["ws-opts"]["headers"] = json!({})
            }
        }
        "trojan" | "anytls" | "tuic" => {
            if let Some(sni) = c.as_object_mut().unwrap().remove("servername") {
                c["sni"] = sni
            }
            if u.scheme() == "tuic" {
                c["version"] = json!(5);
                c["udp-relay-mode"] =
                    json!(query("udp_relay_mode").unwrap_or_else(|| "native".into()));
                c["congestion-controller"] =
                    json!(query("congestion_control").unwrap_or_else(|| "cubic".into()));
                if c["alpn"].is_null() {
                    c["alpn"] = json!(["h3"])
                }
            }
        }
        "hy2" | "hysteria2" => c["tfo"] = json!(query("fastopen").as_deref() == Some("1")),
        _ => {}
    }
    if let Some(alpn) = c["alpn"].as_str() {
        c["alpn"] = json!(alpn.split(',').collect::<Vec<_>>())
    }
    Ok(c)
}

pub(super) fn generate(c: &Value, name: &str) -> Result<String> {
    let kind = string(&c["type"]);
    let host = string(&c["server"]);
    let port = &c["port"];
    let addr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let label = if name.is_empty() {
        format!("{kind} {host}:{port}")
    } else {
        name.to_owned()
    };
    let user = string(&c["username"]);
    let pass = string(&c["password"]);
    match kind {
        "http" => {
            if !c["tls"].is_null() && !c["tls"].is_boolean() {
                return Err("invalid");
            }
            let scheme = if c["tls"] == true { "https" } else { "http" };
            let mut url = Url::parse(&format!("{scheme}://{addr}")).map_err(|_| LOSS)?;
            url.set_username(user).map_err(|_| LOSS)?;
            if !pass.is_empty() {
                url.set_password(Some(pass)).map_err(|_| LOSS)?
            }
            Ok(url.to_string())
        }
        "socks5" => Ok(format!(
            "socks://{}@{addr}#{label}",
            escape(&STANDARD.encode(format!("{user}:{pass}")))
        )),
        "ss" => Ok(format!(
            "ss://{}@{addr}?udp=1#{}",
            STANDARD.encode(format!("{}:{pass}", string(&c["cipher"]))),
            escape(&label)
        )),
        "trojan" | "hysteria2" => {
            let suffix = if kind == "trojan" { "&type=tcp" } else { "" };
            Ok(format!(
                "{kind}://{}@{addr}?sni={}{suffix}#{}",
                escape(pass),
                escape(string(&c["sni"])),
                escape(&label)
            ))
        }
        "tuic" => Ok(format!(
            "tuic://{}:{}@{addr}?udp=true&sni={}&alpn=h3&congestion_control=cubic&udp_relay_mode=native#{}",
            string(&c["uuid"]),
            escape(pass),
            escape(string(&c["sni"])),
            escape(&label)
        )),
        "vmess" => {
            let mut body = json!({"v":"2","ps":label,"add":host,"port":port.to_string(),"id":c["uuid"],"aid":c["alterId"].to_string(),"scy":c["cipher"],"net":c["network"],"type":"","tls":if c["tls"]==true{"tls"}else{""},"sni":string(&c["servername"])});
            if let Some(path) = c["ws-opts"]["path"].as_str() {
                body["path"] = json!(path);
            }
            Ok(format!("vmess://{}", STANDARD.encode(body.to_string())))
        }
        "vless" => {
            let reality = &c["reality-opts"];
            let security = if !reality.is_null() {
                "reality"
            } else if c["tls"] == true {
                "tls"
            } else {
                "none"
            };
            let mut q = vec![
                format!("security={security}"),
                format!("type={}", escape(string(&c["network"]))),
            ];
            if c["network"] == "grpc" {
                q.push("mode=gun".into());
            }
            for (key, v) in [
                ("path", &c["ws-opts"]["path"]),
                ("host", &c["ws-opts"]["headers"]["Host"]),
                ("serviceName", &c["grpc-opts"]["grpc-service-name"]),
                ("flow", &c["flow"]),
            ] {
                if let Some(s) = v.as_str() {
                    q.push(format!("{key}={}", escape(s)))
                }
            }
            q.push("packetEncoding=none".into());
            if let Some(a) = c["alpn"].as_array() {
                q.push(format!(
                    "alpn={}",
                    escape(&a.iter().map(string).collect::<Vec<_>>().join(","))
                ))
            }
            if let Some(sni) = c["servername"].as_str() {
                q.push(format!("sni={}", escape(sni)))
            }
            for (key, v) in [
                ("fp", &c["client-fingerprint"]),
                ("sid", &reality["short-id"]),
                ("pbk", &reality["public-key"]),
            ] {
                if let Some(s) = v.as_str() {
                    q.push(format!("{key}={}", escape(s)));
                }
            }
            Ok(format!(
                "vless://{}@{addr}?{}#{}",
                string(&c["uuid"]),
                q.join("&"),
                escape(&label)
            ))
        }
        _ => Err(LOSS),
    }
}
