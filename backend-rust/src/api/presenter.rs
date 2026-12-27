//! Byte-compatible JSON projection of stored nodes.
//!
//! `webman/app/service/NodePresenter.php` exists because `/api/results` does not
//! stream jsonb: the Go API decoded into `domain.Node` and re-marshalled it,
//! which normalises key order and drops/补回 zero values. The frontend depends
//! on the *field set*, so this layer is part of the contract and is reproduced
//! here with the same field tables and the same three-state rules.

use serde_json::{Map, Number, Value};

use super::ipclass;

pub type Obj = Map<String, Value>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Str,
    Bool,
    Num,
    Media,
    Details,
    Attributes,
    IpPure,
    Connectivity,
    Exit,
    Lifecycle,
    Classification,
    Attempts,
    TypeEvidenceList,
    EvidenceList,
    NullableBool,
    Object,
}

pub struct Field(pub &'static str, pub bool, pub Kind);

macro_rules! f {
    ($name:literal, $omit:expr, $kind:ident) => {
        Field($name, $omit, Kind::$kind)
    };
}

pub const NODE_FIELDS: &[Field] = &[
    f!("name", true, Str),
    f!("baseName", true, Str),
    f!("type", true, Str),
    f!("server", true, Str),
    f!("port", true, Str),
    f!("sni", true, Str),
    f!("tls", false, Bool),
    f!("reality", true, Bool),
    f!("udp", false, Bool),
    f!("network", true, Str),
    f!("speed", false, Num),
    f!("country", true, Str),
    f!("claimedCountry", true, Str),
    f!("ip", true, Str),
    f!("ipRisk", true, Str),
    f!("media", true, Media),
    f!("subTag", true, Str),
    f!("details", true, Details),
    f!("rawLink", true, Str),
    f!("rawConfig", true, Object),
    f!("ippure", true, IpPure),
    f!("connectivity", true, Connectivity),
    f!("exit", true, Exit),
    f!("lifecycle", true, Lifecycle),
    f!("addedAt", true, Str),
    f!("checkedAt", true, Str),
    f!("speedTest", true, Bool),
    f!("mediaCheck", true, Bool),
];

pub const IPPURE_FIELDS: &[Field] = &[
    f!("classification", true, Classification),
    f!("checkedAt", false, Str),
    f!("attempts", false, Num),
    f!("status", true, Str),
    f!("ip", true, Str),
    f!("asn", true, Str),
    f!("asnOrganization", true, Str),
    f!("source", true, Str),
    f!("attributes", true, Attributes),
    f!("humanPercent", true, Num),
    f!("botPercent", true, Num),
    f!("trafficRatioStatus", true, Str),
    f!("trafficRatioCheckedAt", true, Str),
    f!("score", true, Num),
    f!("label", true, Str),
    f!("country", true, Str),
    f!("addressFamily", true, Num),
    f!("queryTarget", true, Str),
    f!("exitIPSource", true, Str),
    f!("exitIPMode", true, Str),
    f!("exitIPVersion", true, Num),
    f!("exitIPProbeVersion", true, Num),
    f!("queryMode", true, Str),
    f!("transportMode", true, Str),
    f!("signatureVersion", true, Num),
    f!("failureStage", true, Str),
    f!("shareLinkVersion", true, Num),
    f!("error", true, Str),
    f!("exitIPAttempts", true, Attempts),
    f!("organizationAttempts", true, Num),
    f!("organizationCheckedAt", true, Str),
    f!("githubReachable", true, Bool),
    f!("riskProvider", true, Str),
    f!("ipfinal", true, Object),
    f!("ipfinalQueryStatus", true, Str),
    f!("ipfinalQueryError", true, Str),
    f!("ipfinalQueryAttemptAt", true, Str),
];

pub const CONNECTIVITY_FIELDS: &[Field] = &[
    f!("checkedAt", false, Str),
    f!("reachable", false, Bool),
    f!("confirmedDead", true, Bool),
    f!("error", true, Str),
];

pub const EXIT_FIELDS: &[Field] = &[
    f!("ip", true, Str),
    f!("checkedAt", false, Str),
    f!("version", false, Num),
    f!("source", true, Str),
    f!("country", true, Str),
    f!("addressFamily", true, Num),
    f!("verified", false, Bool),
    f!("error", true, Str),
];

pub const LIFECYCLE_FIELDS: &[Field] = &[
    f!("status", false, Str),
    f!("retiredAt", true, Str),
    f!("reason", true, Str),
];

pub const CLASSIFICATION_FIELDS: &[Field] = &[
    f!("version", false, Num),
    f!("ip", false, Str),
    f!("checkedAt", false, Str),
    f!("state", false, Str),
    f!("types", true, TypeEvidenceList),
    f!("evidence", true, EvidenceList),
];

pub const TYPE_EVIDENCE_FIELDS: &[Field] = &[
    f!("provider", false, Str),
    f!("usageType", true, Str),
    f!("companyType", true, Str),
];

pub const EVIDENCE_FIELDS: &[Field] = &[
    f!("queryStatus", true, Str),
    f!("httpStatus", true, Num),
    f!("provider", false, Str),
    f!("checkedAt", false, Str),
    f!("ip", false, Str),
    f!("asn", true, Str),
    f!("asnType", true, Str),
    f!("companyType", true, Str),
    f!("usageType", true, Str),
    f!("hosting", true, NullableBool),
    f!("vpn", false, Bool),
    f!("proxy", false, Bool),
    f!("outcome", false, Str),
];

pub const ATTEMPT_FIELDS: &[Field] = &[
    f!("provider", false, Str),
    f!("endpoint", false, Str),
    f!("round", false, Num),
    f!("elapsedMs", false, Num),
    f!("code", true, Str),
];

pub fn as_object(value: &Value) -> &Obj {
    static EMPTY: std::sync::LazyLock<Obj> = std::sync::LazyLock::new(Obj::new);
    match value {
        Value::Object(map) => map,
        _ => &EMPTY,
    }
}

pub fn render_nodes(payloads: &[Value]) -> Vec<Value> {
    payloads
        .iter()
        .map(|payload| Value::Object(render_shaped(as_object(payload), NODE_FIELDS)))
        .map(|node| public_node(node))
        .collect()
}

pub fn render_node(payload: &Value) -> Value {
    public_node(Value::Object(render_shaped(
        as_object(payload),
        NODE_FIELDS,
    )))
}

fn public_node(node: Value) -> Value {
    let mut map = match node {
        Value::Object(map) => map,
        other => return other,
    };
    // Defence in depth: the live view already strips these; never leak them.
    for key in ["rawLink", "generatedLink", "rawConfig"] {
        map.remove(key);
    }
    Value::Object(map)
}

pub fn render_shaped(payload: &Obj, fields: &[Field]) -> Obj {
    let mut out = Obj::new();
    for Field(name, omit, kind) in fields {
        let present = payload.contains_key(*name);
        let raw = payload.get(*name).unwrap_or(&Value::Null);
        let is_null = present && raw.is_null();

        if !is_empty(raw) {
            out.insert((*name).to_string(), convert(*kind, raw));
            continue;
        }

        let changed = (present && *omit) || (!present && !*omit) || is_null;
        if !changed {
            if !*omit {
                out.insert((*name).to_string(), zero(*kind));
            }
            continue;
        }
        if !present {
            // The payload never had the key and the field is non-omitempty:
            // the Go encoder would have emitted a zero, PHP drops it. Match PHP.
            continue;
        }
        out.insert(
            (*name).to_string(),
            if is_null { Value::Null } else { zero(*kind) },
        );
    }
    out
}

pub fn render_plain(payload: &Obj, fields: &[Field]) -> Obj {
    let mut out = Obj::new();
    for Field(name, omit, kind) in fields {
        let present = payload.contains_key(*name);
        let raw = payload.get(*name).unwrap_or(&Value::Null);
        let empty = if *kind == Kind::NullableBool {
            raw.is_null()
        } else {
            is_empty(raw)
        };
        if *omit && empty {
            continue;
        }
        out.insert(
            (*name).to_string(),
            if present {
                convert(*kind, raw)
            } else {
                zero(*kind)
            },
        );
    }
    out
}

pub fn is_empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v == 0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    }
}

pub fn zero(kind: Kind) -> Value {
    match kind {
        Kind::Bool => Value::Bool(false),
        Kind::Num => Value::Number(Number::from(0)),
        Kind::Media | Kind::Details | Kind::Attributes | Kind::Attempts => Value::Array(Vec::new()),
        Kind::Str => Value::String(String::new()),
        _ => Value::Null,
    }
}

pub fn convert(kind: Kind, value: &Value) -> Value {
    match kind {
        Kind::Str => Value::String(scalar_string(value)),
        Kind::Bool => Value::Bool(php_bool(value)),
        Kind::Num => number(value),
        Kind::Media => array_of(value, &|item| raw_value(item)),
        Kind::Details => array_of(value, &|item| {
            let obj = as_object(item);
            let mut out = Obj::new();
            out.insert(
                "k".into(),
                Value::String(if obj.contains_key("k") {
                    scalar_string(&obj["k"])
                } else {
                    String::new()
                }),
            );
            out.insert(
                "v".into(),
                Value::String(if obj.contains_key("v") {
                    scalar_string(&obj["v"])
                } else {
                    String::new()
                }),
            );
            Value::Object(out)
        }),
        Kind::Attributes => array_of(value, &|item| Value::String(scalar_string(item))),
        Kind::IpPure => {
            let normalized = ipclass::normalize(as_object(value));
            Value::Object(render_shaped(&normalized, IPPURE_FIELDS))
        }
        Kind::Connectivity => Value::Object(render_plain(as_object(value), CONNECTIVITY_FIELDS)),
        Kind::Exit => Value::Object(render_plain(as_object(value), EXIT_FIELDS)),
        Kind::Lifecycle => Value::Object(render_plain(as_object(value), LIFECYCLE_FIELDS)),
        Kind::Classification => {
            Value::Object(render_plain(as_object(value), CLASSIFICATION_FIELDS))
        }
        Kind::Attempts => array_of(value, &|item| {
            Value::Object(render_plain(as_object(item), ATTEMPT_FIELDS))
        }),
        Kind::TypeEvidenceList => array_of(value, &|item| {
            Value::Object(render_plain(as_object(item), TYPE_EVIDENCE_FIELDS))
        }),
        Kind::EvidenceList => array_of(value, &|item| {
            Value::Object(render_plain(as_object(item), EVIDENCE_FIELDS))
        }),
        Kind::NullableBool => {
            if value.is_null() {
                Value::Null
            } else {
                Value::Bool(php_bool(value))
            }
        }
        Kind::Object => raw_value(value),
    }
}

fn array_of(value: &Value, convert: &dyn Fn(&Value) -> Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(convert).collect()),
        _ => Value::Array(Vec::new()),
    }
}

pub fn raw_value(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Obj::new();
            for (key, item) in map {
                out.insert(key.clone(), raw_value(item));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(raw_value).collect()),
        other => other.clone(),
    }
}

/// PHP's `(string)` cast for scalars.
pub fn scalar_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(true) => "true".into(),
        Value::Bool(false) => "false".into(),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return i.to_string();
            }
            if let Some(u) = n.as_u64() {
                return u.to_string();
            }
            let f = n.as_f64().unwrap_or(0.0);
            if f.fract() == 0.0 && f.abs() < 9.0e15 {
                (f as i64).to_string()
            } else {
                f.to_string()
            }
        }
        _ => String::new(),
    }
}

/// PHP's `(string)` cast, where `true` becomes `"1"` (used by voting fields).
pub fn php_string(value: &Value) -> String {
    match value {
        Value::Bool(true) => "1".into(),
        Value::Bool(false) => String::new(),
        other => scalar_string(other),
    }
}

pub fn php_bool(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0),
        Value::String(s) => !s.is_empty() && s != "0",
        Value::Array(a) => !a.is_empty(),
        // stdClass is always truthy, including an empty one.
        Value::Object(_) => true,
    }
}

/// `JsonResponse::number`: integral floats print as integers.
pub fn number(value: &Value) -> Value {
    match value {
        Value::Null => Value::Number(Number::from(0)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Value::Number(Number::from(i));
            }
            if let Some(u) = n.as_u64() {
                return Value::Number(Number::from(u));
            }
            num_value(n.as_f64().unwrap_or(0.0))
        }
        Value::String(s) => {
            if s.is_empty() {
                return Value::Number(Number::from(0));
            }
            num_value(s.parse::<f64>().unwrap_or(0.0))
        }
        _ => Value::Number(Number::from(0)),
    }
}

pub fn num_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        Value::Number(Number::from(value as i64))
    } else {
        Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Number(Number::from(0)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn node_order_and_credentials() {
        let payload = json!({
            "name": "🇺🇸 A",
            "type": "vless",
            "port": 443,
            "tls": true,
            "speed": 0.0,
            "media": [],
            "rawLink": "vless://secret",
            "rawConfig": {"uuid": "secret"},
            "unknownKey": 1
        });
        let out = render_node(&payload);
        let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
        assert_eq!(keys.first().map(|s| s.as_str()), Some("name"));
        assert!(out.get("rawLink").is_none());
        assert!(out.get("rawConfig").is_none());
        assert!(out.get("unknownKey").is_none());
        assert_eq!(out["port"], "443");
        assert_eq!(out["speed"], 0);
        assert_eq!(out["media"], json!([]));
        // tls is non-omitempty and present → stays true
        assert_eq!(out["tls"], true);
        // udp absent and non-omitempty → dropped
        assert!(out.get("udp").is_none());
    }

    #[test]
    fn null_keeps_null_for_present_field() {
        let payload = json!({"name": null, "type": "ss", "tls": null});
        let out = render_node(&payload);
        assert_eq!(out["name"], Value::Null);
        assert!(out.get("type").is_some());
    }

    #[test]
    fn connectivity_plain_semantics() {
        let out = convert(
            Kind::Connectivity,
            &json!({"checkedAt": "t", "reachable": true, "error": "", "unknown": 1}),
        );
        assert_eq!(out["checkedAt"], "t");
        assert_eq!(out["reachable"], true);
        assert!(out.get("confirmedDead").is_none());
        assert!(out.get("error").is_none());
        assert!(out.get("unknown").is_none());
    }

    #[test]
    fn ip_attribute_voting_rewrites_state() {
        let value = json!({
            "ip": "1.2.3.4",
            "classification": {
                "version": 8,
                "ip": "1.2.3.4",
                "checkedAt": "2026-01-01T00:00:00Z",
                "state": "unknown",
                "types": [
                    {"provider": "a", "usageType": "住宅IP"},
                    {"provider": "b", "usageType": "住宅IP"},
                    {"provider": "c", "usageType": "机房IP"}
                ],
                "evidence": []
            },
            "attributes": ["住宅IP", "性质未知", "美国"]
        });
        let out = convert(Kind::IpPure, &value);
        assert_eq!(out["classification"]["state"], "residential");
        assert_eq!(out["attributes"], json!(["美国", "住宅IP"]));
        // `attempts` is non-omitempty but absent: the shaped encoder drops it.
        assert!(out.get("attempts").is_none());
    }

    #[test]
    fn ipfinal_fields_pass_through_ip_pure_projection() {
        let value = json!({
            "ip": "1.2.3.4",
            "status": "success",
            "score": 47,
            "label": "轻度风险",
            "riskProvider": "ippure",
            "ipfinal": {
                "purity": 53,
                "level": "低风险",
                "ipType": "residential",
                "isNative": true,
                "humanRatio": 86.37,
                "factors": [{"key": "proxy", "hit": 1, "total": 5}],
                "blacklists": ["Spamhaus DROP"],
                "queryMode": "carrier"
            },
            "ipfinalQueryStatus": "success",
            "ipfinalQueryAttemptAt": "2026-12-27T03:00:00Z"
        });
        let out = convert(Kind::IpPure, &value);
        assert_eq!(out["riskProvider"], "ippure");
        assert_eq!(out["ipfinal"]["purity"], 53);
        assert_eq!(out["ipfinal"]["factors"][0]["key"], "proxy");
        assert_eq!(out["ipfinal"]["blacklists"], json!(["Spamhaus DROP"]));
        assert_eq!(out["ipfinalQueryStatus"], "success");
        assert!(out.get("ipfinalQueryError").is_none());

        let without = convert(Kind::IpPure, &json!({"ip": "1.2.3.4", "status": "success"}));
        assert!(without.get("ipfinal").is_none());
        assert!(without.get("riskProvider").is_none());
    }
}
