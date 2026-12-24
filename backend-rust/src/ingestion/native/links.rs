use super::*;
use crate::domain::sharelink;
use percent_encoding::percent_decode_str;
use serde_json::Map;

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
fn query(u: &Url, key: &str) -> Option<String> {
    u.query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
}
fn flag(u: &Url, key: &str) -> bool {
    query(u, key).is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}
fn insert_opt(c: &mut Value, key: &str, value: Option<String>) {
    if let Some(value) = value {
        if !value.is_empty() {
            c[key] = json!(value);
        }
    }
}
fn bracketize(link: &str) -> Option<String> {
    let (scheme, rest) = link.split_once("://")?;
    let (head, fragment) = match rest.split_once('#') {
        Some((head, tail)) => (head, Some(tail)),
        None => (rest, None),
    };
    let (authority_part, query_part) = match head.split_once('?') {
        Some((h, q)) => (h, Some(q)),
        None => (head, None),
    };
    let (userinfo, authority) = match authority_part.rsplit_once('@') {
        Some((u, a)) => (Some(u), a),
        None => (None, authority_part),
    };
    if authority.starts_with('[') || authority.matches(':').count() < 2 {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    if port.is_empty() || !port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mut out = format!("{scheme}://");
    if let Some(userinfo) = userinfo {
        out.push_str(userinfo);
        out.push('@');
    }
    out.push('[');
    out.push_str(host);
    out.push_str("]:");
    out.push_str(port);
    if let Some(q) = query_part {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    Some(out)
}
fn url_for(link: &str) -> Result<Url> {
    match Url::parse(link) {
        Ok(u) => Ok(u),
        Err(_) => {
            let fixed = bracketize(link).ok_or("invalid")?;
            Url::parse(&fixed).map_err(|_| "invalid")
        }
    }
}
fn parse_basic(link: &str, scheme: &str) -> Result<Value> {
    let u = url_for(link)?;
    let host = u.host_str().unwrap_or_default().trim_matches(['[', ']']);
    let http = scheme.starts_with("http");
    if http && (u.query().is_some_and(|s| !s.is_empty()) || u.path() != "/") {
        return Err("invalid");
    }
    let mut c = json!({
        "type": if http { "http" } else { "socks5" },
        "server": host,
        "port": u.port_or_known_default().ok_or("invalid")?
    });
    if scheme == "https" {
        c["tls"] = json!(true);
    } else if scheme == "socks5" {
        c["tls"] = json!(false);
    }
    let mut user = unescape(u.username())?;
    let mut pass = unescape(u.password().unwrap_or_default())?;
    if !http && !user.is_empty() && u.password().is_none() {
        if scheme == "socks" {
            let decoded = decode(&user).ok().or_else(|| {
                decode(user.trim_end_matches('=')).ok()
            });
            match decoded.and_then(|auth| {
                let (a, b) = auth.split_once(':')?;
                Some((a.to_string(), b.to_string()))
            }) {
                Some((a, b)) => {
                    user = a;
                    pass = b;
                }
                None => {
                    user.clear();
                    pass.clear();
                }
            }
        } else if scheme == "socks5" {
            let authority = link
                .split_once("://")
                .map(|(_, rest)| rest)
                .unwrap_or_default()
                .split(['?', '#'])
                .next()
                .unwrap_or_default()
                .trim_end_matches('/');
            if let Some((server, _)) = authority.rsplit_once(':') {
                c["server"] = json!(server.trim_end_matches(']'));
            }
            user.clear();
            pass.clear();
        }
    }
    if !user.is_empty() {
        c["username"] = json!(user);
    }
    if !pass.is_empty() {
        c["password"] = json!(pass);
    }
    Ok(c)
}
fn parse_ss_link(link: &str) -> Result<Value> {
    let source = link
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let mut c = Value::Object(sharelink::parse(source).map_err(|_| "invalid")?);
    let u = match url_for(link) {
        Ok(u) => u,
        Err(_) => return Ok(c),
    };
    let Some(plugin) = query(&u, "plugin") else {
        return Ok(c);
    };
    let mut parts = plugin.split(';');
    let name = parts.next().unwrap_or_default();
    match name {
        "v2ray-plugin" => {
            let mut opts = Map::new();
            opts.insert("mode".into(), json!("websocket"));
            let mut tls = false;
            for part in parts {
                if part.is_empty() {
                    continue;
                }
                match part.split_once('=') {
                    Some(("host" | "obfs-host", v)) if !v.is_empty() => {
                        opts.insert("host".into(), json!(v));
                    }
                    Some(("path", v)) if !v.is_empty() => {
                        opts.insert("path".into(), json!(v));
                    }
                    Some(("mode" | "obfs", v)) => {
                        if v != "websocket" {
                            return Err("invalid");
                        }
                        opts.insert("mode".into(), json!(v));
                    }
                    None if part == "tls" => tls = true,
                    _ => return Err("invalid"),
                }
            }
            if tls {
                opts.insert("tls".into(), json!(true));
            }
            opts.insert("skip-cert-verify".into(), json!(false));
            c["plugin"] = json!("v2ray-plugin");
            c["plugin-opts"] = Value::Object(opts);
        }
        "obfs-local" | "simple-obfs" => {
            let mut opts = Map::new();
            for part in parts {
                if part.is_empty() {
                    continue;
                }
                if let Some(("obfs", v)) = part.split_once('=') {
                    if !v.is_empty() {
                        opts.insert("mode".into(), json!(v));
                    }
                } else if let Some(("obfs-host", v)) = part.split_once('=') {
                    if !v.is_empty() {
                        opts.insert("host".into(), json!(v));
                    }
                }
            }
            c["plugin"] = json!("obfs");
            c["plugin-opts"] = Value::Object(opts);
        }
        _ => return Err("invalid"),
    }
    Ok(c)
}
fn parse_vmess_link(link: &str) -> Result<Value> {
    let mut c = Value::Object(sharelink::parse(link).map_err(|_| "invalid")?);
    let payload = link
        .split_once("://")
        .ok_or("invalid")?
        .1
        .split('#')
        .next()
        .unwrap_or_default();
    let v: Value = serde_json::from_str(&decode(payload)?).map_err(|_| "invalid")?;
    if c["cipher"].is_null() {
        c["cipher"] = json!("auto");
    }
    if c["alterId"].is_null() {
        c["alterId"] = json!(match &v["aid"] {
            Value::String(s) => s.parse::<u32>().unwrap_or(0),
            Value::Number(n) => n.as_u64().unwrap_or(0) as u32,
            _ => 0,
        });
    }
    let network = string(&c["network"]).to_owned();
    if network == "ws" {
        if c["ws-opts"]["headers"].is_null() {
            c["ws-opts"]["headers"] = json!({});
        }
        if c["ws-opts"]["path"].as_str().is_none_or(str::is_empty) {
            c["ws-opts"]["path"] = json!("/");
        }
    }
    if network == "grpc" {
        if let Some(service) = v["path"].as_str().filter(|s| !s.is_empty()) {
            c["grpc-opts"] = json!({"grpc-service-name": service});
        } else {
            c["network"] = json!("tcp");
        }
    }
    if v["type"].as_str() == Some("http") {
        let path = v["path"].as_str().filter(|s| !s.is_empty()).unwrap_or("/");
        let host_header = v["host"].as_str().filter(|s| !s.is_empty());
        let mut opts = Map::new();
        opts.insert("path".into(), json!([path]));
        let mut headers = Map::new();
        if let Some(host_header) = host_header {
            headers.insert("Host".into(), json!([host_header]));
        }
        opts.insert("headers".into(), Value::Object(headers));
        c["network"] = json!("http");
        c["http-opts"] = Value::Object(opts);
        if let Some(m) = c.as_object_mut() {
            m.remove("ws-opts");
            m.remove("grpc-opts");
        }
    }
    if c["tls"] != true {
        if let Some(m) = c.as_object_mut() {
            m.remove("servername");
        }
    }
    if let Some(alpn) = c["alpn"].as_str() {
        c["alpn"] = json!(alpn.split(',').collect::<Vec<_>>());
    }
    Ok(c)
}
fn parse_url_link(link: &str, scheme: &str) -> Result<Value> {
    let fixed = match Url::parse(link) {
        Ok(_) => link.to_owned(),
        Err(_) => bracketize(link).ok_or("invalid")?,
    };
    let u = Url::parse(&fixed).map_err(|_| "invalid")?;
    let mut c = Value::Object(sharelink::parse(&fixed).map_err(|_| "invalid")?);
    match scheme {
        "vless" => {
            if let Some(sni) = query(&u, "sni").filter(|s| !s.is_empty()) {
                c["servername"] = json!(sni);
            }
            if let Some(enc) = query(&u, "encryption").filter(|s| !s.is_empty()) {
                c["encryption"] = json!(enc);
            }
            if !c["reality-opts"].is_null() && c["client-fingerprint"].is_null() {
                c["client-fingerprint"] = json!("chrome");
            }
        }
        "trojan" => {
            if let Some(sni) = c.as_object_mut().unwrap().remove("servername") {
                c["sni"] = sni;
            }
            if c["network"] == "grpc" {
                let mut grpc = Map::new();
                if let Some(service) = query(&u, "serviceName")
                    .or_else(|| query(&u, "servicename"))
                    .filter(|s| !s.is_empty())
                {
                    grpc.insert("grpc-service-name".into(), json!(service));
                }
                c["grpc-opts"] = Value::Object(grpc);
            }
        }
        "tuic" => {
            if let Some(sni) = c.as_object_mut().unwrap().remove("servername") {
                c["sni"] = sni;
            }
            c["version"] = json!(5);
            c["udp-relay-mode"] =
                json!(query(&u, "udp_relay_mode").filter(|s| !s.is_empty()).unwrap_or_else(|| "native".into()));
            c["congestion-controller"] = json!(query(&u, "congestion_control")
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "cubic".into()));
            if c["alpn"].is_null() {
                c["alpn"] = json!(["h3"]);
            }
            if query(&u, "reduce_rtt").is_some() {
                c["reduce-rtt"] = json!(flag(&u, "reduce_rtt"));
            }
            if query(&u, "disable_sni").is_some() {
                c["disable-sni"] = json!(flag(&u, "disable_sni"));
            }
        }
        "anytls" => {
            if let Some(sni) = c.as_object_mut().unwrap().remove("servername") {
                c["sni"] = sni;
            }
            if let Some(fp) = query(&u, "fp").filter(|s| !s.is_empty()) {
                c["client-fingerprint"] = json!(fp);
                c["fp"] = json!(fp);
            }
        }
        _ => {}
    }
    if let Some(alpn) = c["alpn"].as_str() {
        c["alpn"] = json!(alpn.split(',').collect::<Vec<_>>());
    }
    Ok(c)
}
fn parse_hy2(link: &str) -> Result<Value> {
    let u = url_for(link)?;
    let host = u.host_str().ok_or("invalid")?.trim_matches(['[', ']']);
    let port = u.port().ok_or("invalid")?;
    let mut c = json!({"type":"hysteria2","server":host,"port":port});
    insert_opt(&mut c, "password", Some(unescape(u.username())?).filter(|s| !s.is_empty()));
    insert_opt(&mut c, "sni", query(&u, "sni"));
    insert_opt(&mut c, "obfs", query(&u, "obfs"));
    insert_opt(&mut c, "obfs-password", query(&u, "obfs-password"));
    insert_opt(&mut c, "ports", query(&u, "mport"));
    if flag(&u, "insecure") {
        c["skip-cert-verify"] = json!(true);
    }
    c["tfo"] = json!(query(&u, "fastopen").as_deref() == Some("1"));
    Ok(c)
}
fn parse_hysteria1(link: &str) -> Result<Value> {
    let u = url_for(link)?;
    let host = u.host_str().ok_or("invalid")?.trim_matches(['[', ']']);
    let port = u.port().ok_or("invalid")?;
    let mut c = json!({"type":"hysteria","server":host,"port":port});
    insert_opt(&mut c, "auth-str", query(&u, "auth"));
    insert_opt(
        &mut c,
        "sni",
        query(&u, "peer").or_else(|| query(&u, "sni")),
    );
    insert_opt(&mut c, "up", query(&u, "upmbps"));
    insert_opt(&mut c, "down", query(&u, "downmbps"));
    insert_opt(&mut c, "obfs", query(&u, "obfsParam"));
    c["protocol"] =
        json!(query(&u, "protocol").filter(|s| !s.is_empty()).unwrap_or_else(|| "udp".into()));
    if flag(&u, "insecure") {
        c["skip-cert-verify"] = json!(true);
    }
    Ok(c)
}

fn parse_wireguard(link: &str) -> Result<Value> {
    let u = url_for(link)?;
    let host = u.host_str().ok_or("invalid")?.trim_matches(['[', ']']);
    let port = u.port().ok_or("invalid")?;
    let mut c = json!({"type":"wireguard","server":host,"port":port});
    insert_opt(&mut c, "private-key", Some(unescape(u.username())?).filter(|s| !s.is_empty()));
    for key in ["public-key", "publickey", "public_key"] {
        if let Some(value) = query(&u, key).filter(|s| !s.is_empty()) {
            c["public-key"] = json!(value);
            break;
        }
    }
    for key in ["pre-shared-key", "presharedkey", "preshared-key"] {
        if let Some(value) = query(&u, key).filter(|s| !s.is_empty()) {
            c["pre-shared-key"] = json!(value);
            break;
        }
    }
    if let Some(ip) = query(&u, "ip").or_else(|| query(&u, "address")).filter(|s| !s.is_empty()) {
        c["ip"] = json!(ip);
    }
    Ok(c)
}

pub(super) fn parse(link: &str) -> Result<Value> {
    let (scheme_orig, _) = link.split_once("://").ok_or("invalid")?;
    let scheme = scheme_orig.to_ascii_lowercase();
    match scheme.as_str() {
        "http" | "https" | "socks" | "socks5" => parse_basic(link, &scheme),
        "ss" => parse_ss_link(link),
        "vmess" => parse_vmess_link(link),
        "vless" | "trojan" | "tuic" | "anytls" => parse_url_link(link, &scheme),
        "hysteria2" | "hy2" => parse_hy2(link),
        "hysteria" => parse_hysteria1(link),
        "wireguard" => parse_wireguard(link),
        _ => Err("invalid"),
    }
}

fn addr_of(host: &str, port: &Value) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(super) fn generate(c: &Value, name: &str) -> Result<String> {
    let kind = string(&c["type"]);
    let host = string(&c["server"]);
    let port = &c["port"];
    let addr = addr_of(host, port);
    let label = if name.is_empty() {
        format!("{kind} {host}:{port}")
    } else {
        name.to_owned()
    };
    let user = string(&c["username"]);
    let pass = string(&c["password"]);
    match kind {
        "http" => {
            let view = strip_defaults(clean_value(c.clone()));
            let fields = view.as_object().ok_or("invalid")?;
            let allowed = ["type", "server", "port", "username", "password", "tls"];
            if fields.keys().any(|k| !allowed.contains(&k.as_str())) {
                return Err(LOSS);
            }
            if fields.get("tls").is_some_and(|v| !v.is_boolean()) {
                return Err("invalid");
            }
            let scheme = if view["tls"] == true { "https" } else { "http" };
            let mut url = Url::parse(&format!("{scheme}://{addr}")).map_err(|_| LOSS)?;
            url.set_username(string(&view["username"]))
                .map_err(|_| LOSS)?;
            let password = string(&view["password"]);
            if !password.is_empty() {
                url.set_password(Some(password)).map_err(|_| LOSS)?
            }
            Ok(url.to_string())
        }
        "socks5" => Ok(format!(
            "socks://{}@{addr}#{label}",
            escape(&STANDARD.encode(format!("{user}:{pass}")))
        )),
        "ss" => {
            let b64 = STANDARD.encode(format!("{}:{pass}", string(&c["cipher"])));
            if let Some(plugin) = c["plugin"].as_str() {
                let opts = &c["plugin-opts"];
                let mut parts: Vec<String> = Vec::new();
                match plugin {
                    "v2ray-plugin" => {
                        parts.push("v2ray-plugin".into());
                        if let Some(mode) = opts["mode"].as_str() {
                            parts.push(format!("obfs={mode}"));
                            parts.push(format!("mode={mode}"));
                        }
                        if let Some(host) = opts["host"].as_str() {
                            parts.push(format!("obfs-host={host}"));
                            parts.push(format!("host={host}"));
                        }
                        if let Some(path) = opts["path"].as_str() {
                            parts.push(format!("path={path}"));
                        }
                        if opts["tls"] == true {
                            parts.push("tls".into());
                        }
                    }
                    "obfs" => {
                        parts.push("simple-obfs".into());
                        if let Some(mode) = opts["mode"].as_str() {
                            parts.push(format!("obfs={mode}"));
                        }
                        if let Some(host) = opts["host"].as_str() {
                            parts.push(format!("obfs-host={host}"));
                        }
                    }
                    _ => return Err(LOSS),
                }
                let plugin = escape(&parts.join(";"));
                Ok(format!(
                    "ss://{b64}@{addr}/?plugin={plugin}&udp=1#{}",
                    escape(&label)
                ))
            } else {
                Ok(format!(
                    "ss://{b64}@{addr}?udp=1#{}",
                    escape(&label)
                ))
            }
        }
        "vmess" => {
            let tls = c["tls"] == true;
            let network = string(&c["network"]);
            let mut body = Map::new();
            body.insert("v".into(), json!("2"));
            body.insert("ps".into(), json!(label));
            body.insert("add".into(), json!(host));
            body.insert("port".into(), json!(port.to_string()));
            body.insert("id".into(), c["uuid"].clone());
            body.insert(
                "aid".into(),
                json!(match &c["alterId"] {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => "0".into(),
                }),
            );
            body.insert("scy".into(), c["cipher"].clone());
            body.insert("net".into(), json!(network));
            body.insert(
                "type".into(),
                json!(if network == "grpc" { "gun" } else { "" }),
            );
            body.insert("tls".into(), json!(if tls { "tls" } else { "" }));
            let sni = string(&c["servername"]);
            if !sni.is_empty() {
                body.insert("sni".into(), json!(sni));
            }
            let path = if network == "ws" {
                c["ws-opts"]["path"].as_str()
            } else if network == "grpc" {
                c["grpc-opts"]["grpc-service-name"].as_str()
            } else {
                None
            };
            if let Some(path) = path {
                body.insert("path".into(), json!(path));
            }
            if network == "ws" {
                if let Some(host_header) = c["ws-opts"]["headers"]["Host"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                {
                    body.insert("host".into(), json!(host_header));
                }
            }
            Ok(format!(
                "vmess://{}",
                STANDARD.encode(Value::Object(body).to_string())
            ))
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
            let network = string(&c["network"]);
            let mut q = vec![
                format!("security={security}"),
                format!("type={}", escape(network)),
            ];
            if network == "grpc" {
                q.push("mode=gun".into());
            }
            let path = if network == "ws" {
                c["ws-opts"]["path"].as_str()
            } else if network == "xhttp" {
                c["xhttp-opts"]["path"].as_str()
            } else {
                None
            };
            if let Some(s) = path {
                q.push(format!("path={}", escape(s)));
            }
            let header = if network == "ws" {
                c["ws-opts"]["headers"]["Host"].as_str()
            } else if network == "xhttp" {
                c["xhttp-opts"]["host"].as_str()
            } else {
                None
            };
            if let Some(s) = header {
                q.push(format!("host={}", escape(s)));
            }
            if let Some(s) = c["grpc-opts"]["grpc-service-name"].as_str() {
                q.push(format!("serviceName={}", escape(s)));
            }
            let packet = c["packet-encoding"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("none");
            q.push(format!("packetEncoding={packet}"));
            if let Some(a) = c["alpn"].as_array() {
                q.push(format!(
                    "alpn={}",
                    escape(&a.iter().map(string).collect::<Vec<_>>().join(","))
                ))
            }
            if let Some(sni) = c["servername"].as_str() {
                q.push(format!("sni={}", escape(sni)));
            }
            if let Some(s) = c["client-fingerprint"].as_str() {
                q.push(format!("fp={}", escape(s)));
            }
            if let Some(s) = c["flow"].as_str().filter(|s| !s.is_empty()) {
                q.push(format!("flow={}", escape(s)));
            }
            if network == "xhttp" {
                if let Some(mode) = c["xhttp-opts"]["mode"].as_str().filter(|s| !s.is_empty()) {
                    q.push(format!("mode={}", escape(mode)));
                }
            }
            for (key, v) in [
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
        "trojan" => {
            let network = string(&c["network"]);
            let sni = {
                let value = string(&c["sni"]);
                if value.is_empty() { host } else { value }
            };
            let mut q = vec![format!("sni={}", escape(sni))];
            if c["skip-cert-verify"] == true {
                q.push("allowInsecure=1".into());
            }
            q.push(format!("type={}", escape(network)));
            if network == "ws" {
                if let Some(path) = c["ws-opts"]["path"].as_str() {
                    q.push(format!("path={}", escape(path)));
                }
                if let Some(host_header) = c["ws-opts"]["headers"]["Host"].as_str() {
                    q.push(format!("host={}", escape(host_header)));
                }
            }
            if network == "grpc" {
                if let Some(service) = c["grpc-opts"]["grpc-service-name"].as_str() {
                    q.push(format!("serviceName={}", escape(service)));
                }
                q.push("mode=gun".into());
            }
            if let Some(a) = c["alpn"].as_array() {
                q.push(format!(
                    "alpn={}",
                    escape(&a.iter().map(string).collect::<Vec<_>>().join(","))
                ));
            }
            if let Some(fp) = c["client-fingerprint"].as_str() {
                q.push(format!("fp={}", escape(fp)));
            }
            Ok(format!(
                "trojan://{}@{addr}?{}#{}",
                escape(pass),
                q.join("&"),
                escape(&label)
            ))
        }
        "hysteria" => {
            let fields = c.as_object().ok_or("invalid")?;
            let mut q = Vec::new();
            for (key, value) in fields {
                match key.as_str() {
                    "auth-str" => q.push(format!("auth={}", string(value))),
                    "sni" => q.push(format!("peer={}", string(value))),
                    "up" => q.push(format!("upmbps={}", string(value))),
                    "down" => q.push(format!("downmbps={}", string(value))),
                    "obfs" => q.push(format!("obfsParam={}", string(value))),
                    "protocol" => q.push(format!("protocol={}", string(value))),
                    "skip-cert-verify" if value == true => q.push("insecure=1".into()),
                    "udp" if value == true => q.push("udp=true".into()),
                    _ => {}
                }
            }
            Ok(format!(
                "hysteria://{addr}?{}#{}",
                q.join("&"),
                escape(&label)
            ))
        }
        "hysteria2" => {
            let mut q = Vec::new();
            if c["skip-cert-verify"] == true {
                q.push("insecure=1".into());
            }
            if let Some(obfs) = c["obfs"].as_str().filter(|s| !s.is_empty()) {
                q.push(format!("obfs={}", escape(obfs)));
            }
            if let Some(password) = c["obfs-password"].as_str().filter(|s| !s.is_empty()) {
                q.push(format!("obfs-password={}", escape(password)));
            }
            if let Some(sni) = c["sni"].as_str().filter(|s| !s.is_empty()) {
                q.push(format!("sni={}", escape(sni)));
            }
            if c["tfo"] == true {
                q.push("fastopen=1".into());
            }
            Ok(format!(
                "hysteria2://{}@{addr}?{}#{}",
                escape(pass),
                q.join("&"),
                escape(&label)
            ))
        }
        "tuic" => {
            let fields = c.as_object().ok_or("invalid")?;
            let mut q = Vec::new();
            for (key, value) in fields {
                match key.as_str() {
                    "udp" if value == true => q.push("udp=true".into()),
                    "sni" => q.push(format!("sni={}", escape(string(value)))),
                    "alpn" => {
                        let first = value
                            .as_array()
                            .and_then(|a| a.first())
                            .map(string)
                            .or_else(|| value.as_str())
                            .unwrap_or("");
                        if !first.is_empty() {
                            q.push(format!("alpn={}", escape(first)));
                        }
                    }
                    "congestion-controller" => {
                        q.push(format!("congestion_control={}", string(value)))
                    }
                    "udp-relay-mode" => q.push(format!("udp_relay_mode={}", string(value))),
                    "reduce-rtt" if value == true => q.push("reduce_rtt=1".into()),
                    "disable-sni" if value == true => q.push("disable_sni=1".into()),
                    "skip-cert-verify" if value == true => q.push("allow_insecure=1".into()),
                    _ => {}
                }
            }
            Ok(format!(
                "tuic://{}:{}@{addr}?{}#{}",
                string(&c["uuid"]),
                escape(pass),
                q.join("&"),
                escape(&label)
            ))
        }
        _ => Err(LOSS),
    }
}