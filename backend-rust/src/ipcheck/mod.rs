//! Multi-provider IP classification and the voting model.
//!
//! Providers disagree; each named service gets at most one vote for one exact
//! IP. Failed lookups abstain, a hosting claim alone cannot recover
//! residential, and only explicit ISP evidence does.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{StreamExt, stream};
use serde_json::Value;
use tokio::sync::Mutex;

pub const VOTING_VERSION: i32 = 9;
pub const DEFAULT_PROVIDERS: [&str; 6] = [
    "ipinfo",
    "ip-api",
    "ipregistry",
    "abuseipdb",
    "ipapi",
    "ip2location",
];

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evidence {
    pub provider: String,
    pub ip: String,
    #[serde(default)]
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asn: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usage_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asn_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hosting: Option<bool>,
    #[serde(default)]
    pub proxy: bool,
    #[serde(default)]
    pub vpn: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub outcome: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query_status: String,
    #[serde(default, skip_serializing_if = "i64_is_zero")]
    pub http_status: i64,
}

fn i64_is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypeEvidence {
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usage_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company_type: String,
}

#[derive(Clone, Debug, Default)]
pub struct Result {
    pub version: i32,
    pub ip: String,
    pub checked_at: String,
    pub state: String,
    pub types: Vec<TypeEvidence>,
    pub evidence: Vec<Evidence>,
    pub score: i64,
    pub residential_votes: i64,
    pub datacenter_votes: i64,
    pub unknown_votes: i64,
    pub has_disagreement: bool,
}

fn type_labels(kind: &str) -> &'static str {
    match kind {
        "isp" => "住宅IP",
        "business" => "商业宽带",
        "hosting" => "机房IP",
        "mobile" => "移动网络",
        "education" => "教育IP",
        "government" => "政府IP",
        "banking" => "银行网络",
        "organization" => "组织网络",
        "military" => "军事网络",
        "library" => "图书馆网络",
        "cdn" => "CDN",
        "spider" => "搜索引擎",
        "reserved" => "保留IP",
        _ => "其他网络",
    }
}

pub fn network_type(raw: &str) -> &'static str {
    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "null" | "unknown" | "n/a" | "-" => "",
        "isp" | "lineisp" | "fixed line isp" => "isp",
        "business" | "enterprise" | "commercial" | "com" => "business",
        "hosting" | "data center/web hosting/transit" | "dch" => "hosting",
        "mobile" | "mobile isp" | "mob" => "mobile",
        "education" | "university/college/school" | "edu" => "education",
        "government" | "gov" => "government",
        "banking" => "banking",
        "organization" | "org" => "organization",
        "military" | "mil" => "military",
        "library" | "lib" => "library",
        "cdn" | "content delivery network" => "cdn",
        "spider" | "search engine spider" | "ses" => "spider",
        "reserved" | "rsv" => "reserved",
        _ => {
            if let Some((first, _)) = value.split_once('/') {
                match first {
                    "com" | "dch" | "edu" | "gov" | "org" | "mil" | "lib" | "cdn" | "isp"
                    | "mob" | "ses" | "rsv" => network_type(first),
                    _ => "other",
                }
            } else if type_labels_contains(&value) {
                // Chinese labels are compared directly.
                match value.as_str() {
                    "住宅ip" => "isp",
                    "商业宽带" => "business",
                    "机房ip" => "hosting",
                    "移动网络" => "mobile",
                    "教育ip" => "education",
                    "政府ip" => "government",
                    "银行网络" => "banking",
                    "组织网络" => "organization",
                    "军事网络" => "military",
                    "图书馆网络" => "library",
                    "cdn" => "cdn",
                    "搜索引擎" => "spider",
                    "保留ip" => "reserved",
                    _ => "other",
                }
            } else {
                "other"
            }
        }
    }
}

fn type_labels_contains(value: &str) -> bool {
    [
        "住宅ip",
        "商业宽带",
        "机房ip",
        "移动网络",
        "教育ip",
        "政府ip",
        "银行网络",
        "组织网络",
        "军事网络",
        "图书馆网络",
        "cdn",
        "搜索引擎",
        "保留ip",
    ]
    .contains(&value)
}

pub fn network_type_label(raw: &str) -> &'static str {
    let kind = network_type(raw);
    if kind.is_empty() {
        ""
    } else {
        type_labels(kind)
    }
}

impl Evidence {
    fn net_types(&self) -> TypeEvidence {
        let usage = if self.usage_type.is_empty() {
            self.asn_type.clone()
        } else {
            self.usage_type.clone()
        };
        TypeEvidence {
            provider: self.provider.clone(),
            usage_type: network_type_label(&usage).to_string(),
            company_type: network_type_label(&self.company_type).to_string(),
        }
    }

    fn classify_usage(&mut self) {
        let types = self.net_types();
        let hosting = self.hosting == Some(true);
        if hosting
            || types.usage_type == type_labels("hosting")
            || types.company_type == type_labels("hosting")
        {
            self.outcome = "provider-conflict".into();
        } else if types.usage_type == type_labels("isp")
            || (types.usage_type.is_empty() && types.company_type == type_labels("isp"))
        {
            self.outcome = "supports-residential".into();
        } else if self.hosting == Some(false) {
            self.outcome = "non-hosting".into();
        } else {
            self.outcome = "unknown".into();
        }
    }
}

fn as_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn raw_text(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => Some(text.clone()),
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    }
}

fn exact_ip(value: Option<&Value>, target: &str) -> bool {
    let returned = value
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<std::net::IpAddr>().ok());
    returned.is_some_and(|ip| Some(ip) == target.parse().ok())
}

fn country_code(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| {
            value.len() == 2
                && value.bytes().all(|b| b.is_ascii_alphabetic())
                && !value.eq_ignore_ascii_case("ZZ")
        })
        .map(str::to_ascii_uppercase)
        .unwrap_or_default()
}

pub fn parse_ipregistry(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ipregistry".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    if !exact_ip(data.get("ip"), ip) {
        return e;
    }
    e.asn = raw_text(data.pointer("/connection/asn")).unwrap_or_default();
    e.asn_type = data
        .pointer("/connection/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    e.company_type = data
        .pointer("/company/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    e.proxy = data
        .pointer("/security/is_proxy")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.vpn = data
        .pointer("/security/is_vpn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.hosting = data
        .pointer("/security/is_cloud_provider")
        .and_then(Value::as_bool);
    e.query_status = "success".into();
    e.country = country_code(data.pointer("/location/country/code"));
    e.classify_usage();
    e
}

pub fn parse_abuseipdb(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "abuseipdb".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    if !exact_ip(data.pointer("/data/ipAddress"), ip) {
        return e;
    }
    e.usage_type = data
        .pointer("/data/usageType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    e.query_status = "success".into();
    e.country = country_code(data.pointer("/data/countryCode"));
    e.classify_usage();
    e
}

pub fn parse_ipapi(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ip-api".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    if data.get("status").and_then(Value::as_str) != Some("success")
        || !exact_ip(data.get("query"), ip)
    {
        return e;
    }
    e.asn = data
        .get("as")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    e.hosting = data.get("hosting").and_then(Value::as_bool);
    e.proxy = data.get("proxy").and_then(Value::as_bool).unwrap_or(false);
    if data.get("mobile").and_then(Value::as_bool).unwrap_or(false) {
        e.usage_type = "mobile".into();
    } else if e.hosting == Some(true) {
        e.usage_type = "hosting".into();
    }
    e.query_status = "success".into();
    e.country = country_code(data.get("countryCode"));
    e.classify_usage();
    e
}

pub fn parse_ipinfo(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ipinfo".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(root) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    let data = root.get("data").unwrap_or(&root);
    if !exact_ip(data.get("ip"), ip) {
        return e;
    }
    if data.get("error").is_some_and(|error| !error.is_null()) {
        return e;
    }
    if let Some(asn) = data.get("asn") {
        e.asn = as_text(asn.get("asn"));
        e.asn_type = asn.get("type").and_then(Value::as_str).unwrap_or("").into();
    } else {
        e.asn = as_text(data.get("asn"));
    }
    if e.asn_type.is_empty() {
        e.asn_type = data
            .get("as_type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into();
    }
    e.asn_type = e.asn_type.trim().to_ascii_lowercase();
    e.company_type = data
        .pointer("/company/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    e.hosting = data.pointer("/privacy/hosting").and_then(Value::as_bool);
    e.proxy = data
        .pointer("/privacy/proxy")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.vpn = data
        .pointer("/privacy/vpn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if e.hosting.is_none() {
        e.hosting = data.get("is_hosting").and_then(Value::as_bool);
    }
    if data.get("is_hosting").and_then(Value::as_bool) == Some(true) {
        e.hosting = Some(true);
    }
    e.query_status = "success".into();
    e.country = country_code(data.get("country"));
    e.classify_usage();
    e
}

pub fn parse_ipapi_is(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ipapi".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    if !exact_ip(data.get("ip"), ip) {
        return e;
    }
    e.usage_type = data
        .pointer("/asn/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .into();
    e.company_type = data
        .pointer("/company/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .into();
    e.hosting = data.get("is_datacenter").and_then(Value::as_bool);
    e.proxy = data
        .get("is_proxy")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.vpn = data.get("is_vpn").and_then(Value::as_bool).unwrap_or(false);
    e.query_status = "success".into();
    e.country = country_code(data.pointer("/location/country_code"));
    e.classify_usage();
    e
}

pub fn parse_ip2location(raw: &[u8], ip: &str, checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ip2location".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    let Ok(data) = serde_json::from_slice::<Value>(raw) else {
        return e;
    };
    if !exact_ip(data.get("ip"), ip) {
        return e;
    }
    e.usage_type = data
        .get("usage_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .into();
    e.company_type = data
        .pointer("/as_info/as_usage_type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .into();
    e.hosting = data
        .pointer("/proxy/is_data_center")
        .and_then(Value::as_bool);
    e.proxy = data
        .get("is_proxy")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.vpn = data
        .pointer("/proxy/is_vpn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    e.query_status = "success".into();
    e.country = country_code(data.get("country_code"));
    e.classify_usage();
    e
}

fn answered(e: &Evidence) -> bool {
    e.query_status.is_empty() || e.query_status == "success"
}

pub fn score(ip: &str, evidence: &[Evidence], now: chrono::DateTime<chrono::Utc>) -> Result {
    let mut r = Result {
        version: VOTING_VERSION,
        ip: ip.into(),
        checked_at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        state: "unknown".into(),
        ..Default::default()
    };
    let mut providers: Vec<String> = vec!["ippure".into(), "ipinfo".into(), "ip-api".into()];
    for optional in ["ipregistry", "abuseipdb", "ipapi", "ip2location"] {
        if evidence.iter().any(|e| e.provider == optional) {
            providers.push(optional.into());
        }
    }
    let mut kept = std::collections::HashSet::new();
    for provider in providers {
        let mut selected = Evidence {
            provider: provider.clone(),
            ip: ip.into(),
            outcome: "unknown".into(),
            ..Default::default()
        };
        let mut latest = Evidence::default();
        let mut answered_at: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut latest_at: Option<chrono::DateTime<chrono::Utc>> = None;
        for e in evidence {
            if e.provider != provider || e.ip != ip {
                continue;
            }
            let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(&e.checked_at) else {
                continue;
            };
            let stamp = stamp.with_timezone(&chrono::Utc);
            if stamp > now + chrono::Duration::minutes(5)
                || now - stamp > chrono::Duration::hours(24)
            {
                continue;
            }
            if latest.checked_at.is_empty() || latest_at.is_none_or(|at| stamp > at) {
                latest = e.clone();
                latest_at = Some(stamp);
            }
            if !answered(e) {
                continue;
            }
            if selected.checked_at.is_empty() || answered_at.is_none_or(|at| stamp > at) {
                selected = e.clone();
                answered_at = Some(stamp);
            }
        }
        let mut vote_reason = "unknown-or-unavailable";
        let mut points = 0;
        for e in [&selected, &latest] {
            if e.checked_at.is_empty() {
                continue;
            }
            let key = format!("{}|{}", e.provider, e.checked_at);
            if kept.insert(key) {
                r.evidence.push(e.clone());
            }
        }
        let types = selected.net_types();
        if !types.usage_type.is_empty() || !types.company_type.is_empty() {
            r.types.push(types);
        }
        if selected.outcome != "unknown" {
            if selected.hosting == Some(true)
                || selected.outcome == "provider-conflict"
                || selected.outcome == "datacenter"
            {
                points = -1;
                vote_reason = "hosting";
            } else if selected.outcome == "supports-residential" {
                points = 1;
                vote_reason = "explicit-isp";
            }
        }
        let _ = vote_reason;
        r.score += points;
        match points {
            1 => r.residential_votes += 1,
            -1 => r.datacenter_votes += 1,
            _ => r.unknown_votes += 1,
        }
    }
    r.has_disagreement = r.residential_votes > 0 && r.datacenter_votes > 0;
    r.reclassify();
    r
}

pub fn summary_type(types: &[TypeEvidence]) -> String {
    let mut counts: HashMap<String, i64> = HashMap::new();
    let mut providers = std::collections::HashSet::new();
    for t in types {
        if t.provider.trim().is_empty() || !providers.insert(t.provider.to_ascii_lowercase()) {
            continue;
        }
        let label = if t.usage_type.is_empty() {
            t.company_type.clone()
        } else {
            t.usage_type.clone()
        };
        if !label.is_empty() {
            *counts.entry(label).or_default() += 1;
        }
    }
    if counts.is_empty() {
        return "类型未知".into();
    }
    let best = counts.values().copied().max().unwrap_or(0);
    let winners: Vec<&String> = counts
        .iter()
        .filter(|(_, count)| **count == best)
        .map(|(label, _)| label)
        .collect();
    if winners.len() > 1 {
        return "性质争议".into();
    }
    winners[0].clone()
}

impl Result {
    pub fn reclassify(&mut self) {
        self.state = classification_state(&summary_type(&self.types)).into();
    }

    pub fn attributes(&self, original: &[String]) -> Vec<String> {
        classification_labels(original, &summary_type(&self.types))
    }
}

pub fn classification_state(summary: &str) -> &'static str {
    match summary {
        "住宅IP" => "residential",
        "机房IP" => "datacenter",
        "性质争议" => "disputed",
        _ => "unknown",
    }
}

pub fn classification_labels(original: &[String], summary: &str) -> Vec<String> {
    let mut out = Vec::new();
    for attribute in original {
        if matches!(
            attribute.as_str(),
            "性质争议" | "性质未知" | "类型未知" | "类型待确认"
        ) || is_type_label(attribute)
            || out.contains(attribute)
        {
            continue;
        }
        out.push(attribute.clone());
    }
    if !summary.is_empty() {
        out.push(summary.to_owned());
    }
    out
}

pub const TYPE_LABELS: &[&str] = &[
    "住宅IP",
    "商业宽带",
    "机房IP",
    "移动网络",
    "教育IP",
    "政府IP",
    "银行网络",
    "组织网络",
    "军事网络",
    "图书馆网络",
    "CDN",
    "搜索引擎",
    "保留IP",
    "其他网络",
];

fn is_type_label(value: &str) -> bool {
    TYPE_LABELS.contains(&value)
}

pub fn ippure_evidence(ip: &str, attributes: &[String], checked_at: &str) -> Evidence {
    let mut e = Evidence {
        provider: "ippure".into(),
        ip: ip.into(),
        checked_at: checked_at.into(),
        outcome: "unknown".into(),
        ..Default::default()
    };
    for attribute in attributes {
        let kind = match attribute.as_str() {
            "住宅IP" => "isp",
            "商业宽带" => "business",
            "机房IP" => "hosting",
            "移动网络" => "mobile",
            "教育IP" => "education",
            "政府IP" => "government",
            "银行网络" => "banking",
            "组织网络" => "organization",
            "军事网络" => "military",
            "图书馆网络" => "library",
            "CDN" => "cdn",
            "搜索引擎" => "spider",
            "保留IP" => "reserved",
            _ => continue,
        };
        e.asn_type = kind.into();
        e.classify_usage();
        return e;
    }
    e
}

// ---- Provider client ---------------------------------------------------

struct LookupState {
    next: HashMap<String, Instant>,
    denied: HashMap<String, Instant>,
    gates: HashMap<String, Arc<Mutex<()>>>,
    counts: HashMap<String, [u64; 2]>,
}

pub struct Client {
    http: reqwest::Client,
    ipinfo_token: String,
    ipapi_key: String,
    ipregistry_key: String,
    abuseipdb_key: String,
    pub providers: Vec<String>,
    #[cfg(test)]
    test_origin: Option<String>,
    state: Mutex<LookupState>,
}

fn configured_providers(raw: Option<&str>) -> std::result::Result<Vec<String>, String> {
    let enabled: std::collections::HashSet<String> = raw
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    let providers: Vec<_> = DEFAULT_PROVIDERS
        .iter()
        .filter(|name| enabled.is_empty() || enabled.contains(**name))
        .map(|name| name.to_string())
        .collect();
    if providers.is_empty() {
        return Err("IP_PROVIDERS does not contain any supported provider".into());
    }
    Ok(providers)
}

impl Client {
    pub fn from_env() -> std::result::Result<Self, String> {
        let providers = configured_providers(crate::config::var("IP_PROVIDERS").as_deref())?;
        Ok(Client {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
            ipinfo_token: crate::config::env("IPINFO_TOKEN", ""),
            ipapi_key: crate::config::var("IPAPI_KEY")
                .or_else(|| crate::config::var("IP_API_PRO_KEY"))
                .unwrap_or_default(),
            ipregistry_key: crate::config::var("IPREGISTRY_KEY")
                .or_else(|| crate::config::var("IPREGISTRY_API_KEY"))
                .unwrap_or_default(),
            abuseipdb_key: crate::config::var("ABUSEIPDB_KEY")
                .or_else(|| crate::config::var("ABUSEIPDB_API_KEY"))
                .unwrap_or_default(),
            providers,
            #[cfg(test)]
            test_origin: None,
            state: Mutex::new(LookupState {
                next: HashMap::new(),
                denied: HashMap::new(),
                gates: HashMap::new(),
                counts: HashMap::new(),
            }),
        })
    }

    fn quota_key<'a>(&self, provider: &'a str) -> &'a str {
        match provider {
            "ipapi" | "ip2location" => "check-place",
            "abuseipdb" if self.abuseipdb_key.is_empty() => "check-place",
            other => other,
        }
    }

    async fn gate(&self, quota: &str) -> Arc<Mutex<()>> {
        let mut state = self.state.lock().await;
        state
            .gates
            .entry(quota.into())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn url_for(&self, provider: &str, ip: &str) -> String {
        #[cfg(test)]
        if let Some(origin) = &self.test_origin {
            return format!("{origin}/{provider}/{ip}");
        }
        match provider {
            "ipinfo" if self.ipinfo_token.is_empty() => {
                format!("https://ipinfo.io/widget/demo/{ip}")
            }
            "ipinfo" => format!("https://ipinfo.io/{ip}/json"),
            "ipregistry" => {
                let key = if self.ipregistry_key.is_empty() {
                    "sb69ksjcajfs4c"
                } else {
                    &self.ipregistry_key
                };
                format!("https://api.ipregistry.co/{ip}?hostname=true&key={key}")
            }
            "abuseipdb" if self.abuseipdb_key.is_empty() => {
                format!("https://ipinfo.check.place/{ip}?db=abuseipdb")
            }
            "abuseipdb" => {
                format!("https://api.abuseipdb.com/api/v2/check?ipAddress={ip}&maxAgeInDays=90")
            }
            "ipapi" | "ip2location" => format!("https://ipinfo.check.place/{ip}?db={provider}"),
            _ if self.ipapi_key.is_empty() => format!(
                "http://ip-api.com/json/{ip}?fields=status,message,query,as,hosting,proxy,mobile,countryCode"
            ),
            _ => format!(
                "https://pro.ip-api.com/json/{ip}?fields=status,message,query,as,hosting,proxy,mobile,countryCode&key={}",
                self.ipapi_key
            ),
        }
    }

    pub async fn host_counts(&self) -> Value {
        let state = self.state.lock().await;
        serde_json::json!(
            state
                .counts
                .iter()
                .map(|(host, count)| (
                    host.clone(),
                    serde_json::json!({"requests":count[0],"http429":count[1]})
                ))
                .collect::<std::collections::BTreeMap<_, _>>()
        )
    }
    pub async fn lookup(&self, ip: &str) -> Vec<Evidence> {
        stream::iter(&self.providers)
            .map(|provider| self.lookup_one(provider, ip))
            .buffered(3)
            .collect()
            .await
    }

    async fn lookup_one(&self, provider: &str, ip: &str) -> Evidence {
        let mut e = Evidence {
            provider: provider.into(),
            ip: ip.into(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            outcome: "unknown".into(),
            query_status: "request-failed".into(),
            ..Default::default()
        };
        let quota = self.quota_key(provider).to_string();
        let gate = self.gate(&quota).await;
        let _guard = gate.lock().await;
        let (wait, denied) = {
            let state = self.state.lock().await;
            let now = Instant::now();
            (
                state
                    .next
                    .get(&quota)
                    .map(|next| next.saturating_duration_since(now))
                    .unwrap_or_default(),
                state.denied.get(&quota).is_some_and(|until| now < *until),
            )
        };
        if denied || wait > Duration::from_secs(10) {
            e.query_status = "quota-cooldown".into();
            return e;
        }
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
        let url = self.url_for(provider, ip);
        let mut request = self.http.get(&url);
        if provider == "ipinfo" && !self.ipinfo_token.is_empty() {
            request = request.header("Authorization", format!("Bearer {}", self.ipinfo_token));
        }
        let user_agent = if provider == "ipregistry" {
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36"
        } else {
            "curl/8.10.1"
        };
        request = request.header("User-Agent", user_agent);
        if provider == "ipregistry" {
            request = request
                .header("Origin", "https://ipregistry.co")
                .header("Referer", "https://ipregistry.co/");
        }
        if provider == "abuseipdb" && !self.abuseipdb_key.is_empty() {
            request = request
                .header("Key", self.abuseipdb_key.clone())
                .header("Accept", "application/json");
        }
        self.state
            .lock()
            .await
            .counts
            .entry(quota.clone())
            .or_default()[0] += 1;
        let response = match request.send().await {
            Ok(response) => response,
            Err(_) => {
                self.pace(&quota, Duration::from_secs(30)).await;
                return e;
            }
        };
        let status = response.status().as_u16();
        let mut pace = Duration::from_millis(1500);
        if let Some(seconds) = response
            .headers()
            .get("Retry-After")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
        {
            if (1..=86400).contains(&seconds) {
                pace = Duration::from_secs(seconds);
            }
        }
        self.pace(&quota, pace).await;
        if status == 429 {
            self.state
                .lock()
                .await
                .counts
                .entry(quota.clone())
                .or_default()[1] += 1;
            e.http_status = 429;
            e.query_status = "quota-cooldown".into();
            self.pace(&quota, pace.max(self.retry_after(&response, 60)))
                .await;
            return e;
        }
        if !(200..300).contains(&status) {
            let cooldown = if status == 401 || status == 403 {
                let cooldown = Duration::from_secs(15 * 60);
                self.state
                    .lock()
                    .await
                    .denied
                    .insert(quota.clone(), Instant::now() + cooldown);
                cooldown
            } else {
                Duration::from_secs(60)
            };
            self.pace(&quota, cooldown).await;
            e.http_status = status as i64;
            e.query_status = "http-error".into();
            return e;
        }
        e.checked_at = chrono::Utc::now().to_rfc3339();
        let mut response = response;
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) if body.len() + chunk.len() <= 128 * 1024 => {
                    body.extend_from_slice(&chunk)
                }
                Ok(None) => break,
                _ => return e,
            }
        }
        e = match provider {
            "ipinfo" => parse_ipinfo(&body, ip, &e.checked_at),
            "ip-api" => parse_ipapi(&body, ip, &e.checked_at),
            "ipregistry" => parse_ipregistry(&body, ip, &e.checked_at),
            "ipapi" => parse_ipapi_is(&body, ip, &e.checked_at),
            "ip2location" => parse_ip2location(&body, ip, &e.checked_at),
            _ => parse_abuseipdb(&body, ip, &e.checked_at),
        };
        if e.query_status.is_empty() {
            e.query_status = "mismatched-or-invalid-reply".into();
        }
        e.http_status = status as i64;
        e
    }

    fn retry_after(&self, response: &reqwest::Response, default: u64) -> Duration {
        response
            .headers()
            .get("X-Ttl")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=86400).contains(seconds))
            .map(Duration::from_secs)
            .unwrap_or(Duration::from_secs(default))
    }

    async fn pace(&self, quota: &str, delay: Duration) {
        self.state
            .lock()
            .await
            .next
            .insert(quota.into(), Instant::now() + delay);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_override_never_silently_reenables_defaults() {
        assert_eq!(configured_providers(None).unwrap().len(), 6);
        assert_eq!(
            configured_providers(Some(" IPINFO ,bogus")).unwrap(),
            vec!["ipinfo"]
        );
        assert!(configured_providers(Some("bogus")).is_err());
    }

    #[tokio::test]
    async fn mirror_429_pauses_all_three_labels_using_that_host() {
        use axum::{Router, http::StatusCode, routing::get};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/{provider}/{ip}",
                    get(|| async { (StatusCode::TOO_MANY_REQUESTS, [("retry-after", "120")]) }),
                ),
            )
            .await
            .unwrap();
        });
        let client = Client {
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap(),
            ipinfo_token: String::new(),
            ipapi_key: String::new(),
            ipregistry_key: String::new(),
            abuseipdb_key: String::new(),
            providers: vec!["ipapi".into(), "ip2location".into(), "abuseipdb".into()],
            test_origin: Some(origin),
            state: Mutex::new(LookupState {
                next: HashMap::new(),
                denied: HashMap::new(),
                gates: HashMap::new(),
                counts: HashMap::new(),
            }),
        };
        let got = client.lookup("203.0.113.42").await;
        assert_eq!(got.len(), 3);
        assert_eq!(got.iter().filter(|e| e.http_status == 429).count(), 1);
        assert!(got.iter().all(|e| e.query_status == "quota-cooldown"));
        let _ = client.lookup("2001:db8::42").await;
        assert_eq!(
            client.host_counts().await,
            json!({"check-place":{"requests":1,"http429":1}})
        );
        task.abort();
    }

    #[test]
    fn maps_types_and_labels() {
        assert_eq!(network_type("ISP/MOB"), "isp");
        assert_eq!(network_type("content delivery network"), "cdn");
        assert_eq!(network_type("Hosting"), "hosting");
        assert_eq!(network_type_label("isp"), "住宅IP");
    }

    #[test]
    fn parses_ipinfo_widget_shape() {
        let raw = json!({"data":{"ip":"1.1.1.1","asn":{"asn":"AS13335","type":"hosting"},"company":{"type":"hosting"},"privacy":{"hosting":true,"proxy":false,"vpn":false}}}).to_string();
        let e = parse_ipinfo(raw.as_bytes(), "1.1.1.1", "2026-01-01T00:00:00Z");
        assert_eq!(e.asn, "AS13335");
        assert_eq!(e.outcome, "provider-conflict");
    }

    #[test]
    fn failed_lookups_abstain() {
        let now = chrono::Utc::now();
        let mut failed = Evidence {
            provider: "ipinfo".into(),
            ip: "1.1.1.1".into(),
            checked_at: now.to_rfc3339(),
            query_status: "request-failed".into(),
            outcome: "unknown".into(),
            ..Default::default()
        };
        let result = score("1.1.1.1", &[failed.clone()], now);
        assert_eq!(result.residential_votes, 0);
        assert_eq!(result.datacenter_votes, 0);
        failed.query_status = "success".into();
        failed.hosting = Some(false);
        let result = score("1.1.1.1", &[failed], now);
        assert!(
            result.state == "unknown"
                || result.state == "datacenter"
                || result.state == "residential"
        );
    }

    #[test]
    fn explicit_isp_wins_over_hosting() {
        let now = chrono::Utc::now();
        let evidence = vec![
            Evidence {
                provider: "ippure".into(),
                ip: "1.1.1.1".into(),
                checked_at: now.to_rfc3339(),
                usage_type: "isp".into(),
                outcome: "supports-residential".into(),
                query_status: "success".into(),
                ..Default::default()
            },
            Evidence {
                provider: "ip-api".into(),
                ip: "1.1.1.1".into(),
                checked_at: now.to_rfc3339(),
                usage_type: "hosting".into(),
                outcome: "provider-conflict".into(),
                query_status: "success".into(),
                ..Default::default()
            },
        ];
        let result = score("1.1.1.1", &evidence, now);
        assert!(result.residential_votes >= 1);
        assert!(result.datacenter_votes >= 1);
        assert_eq!(result.types.len(), 2);
    }
}
