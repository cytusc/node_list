//! Signed IPPure client and risk normalisation.
//!
//! The mirror issues a short-lived signing key on the first unsigned request;
//! later requests sign `GET-<url>--<timestamp>` with HMAC-SHA256.

use std::sync::Arc;
use std::time::Duration;

use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use tokio::sync::Mutex;

pub mod ipfinal;

#[derive(Clone, Debug)]
pub struct Error {
    pub status: Option<u16>,
    pub code: String,
    /// Underlying transport or upstream detail for diagnostics only.
    pub detail: String,
    /// Retry-After advertised by the upstream (429/503), when present.
    pub retry_after: Option<Duration>,
}

impl Error {
    fn new(code: &str) -> Self {
        Error {
            status: None,
            code: code.into(),
            detail: String::new(),
            retry_after: None,
        }
    }
    fn http(status: u16) -> Self {
        Error {
            status: Some(status),
            code: format!("http-{status}"),
            detail: String::new(),
            retry_after: None,
        }
    }
    fn transport(err: &reqwest::Error) -> Self {
        let mut detail = err.to_string();
        if let Some(source) = std::error::Error::source(err) {
            let source = source.to_string();
            if !detail.contains(&source) {
                detail.push_str(": ");
                detail.push_str(&source);
            }
        }
        Error {
            status: None,
            code: classify_transport(err),
            detail: detail.chars().take(300).collect(),
            retry_after: None,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.code)
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IppureResult {
    pub ip: String,
    pub asn: String,
    pub asn_organization: String,
    pub source: String,
    pub attributes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub human_percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bot_percent: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub traffic_ratio_status: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub traffic_ratio_error: String,
    pub score: f64,
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country: String,
}

struct SignState {
    key: String,
    offset: i64,
}

pub struct IppureClient {
    origin: String,
    http: reqwest::Client,
    state: Mutex<SignState>,
}

impl IppureClient {
    pub fn from_env() -> Self {
        let origin = crate::config::var("IPPURE_ORIGIN")
            .or_else(|| crate::config::var("IPPURE_API_ORIGIN"))
            .unwrap_or_else(|| "https://api.123169.xyz".into());
        Self::new(&origin)
    }

    pub fn new(origin: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self::with_http(origin, http)
    }

    pub fn with_http(origin: &str, http: reqwest::Client) -> Self {
        IppureClient {
            origin: origin.trim_end_matches('/').to_string(),
            http,
            state: Mutex::new(SignState {
                key: String::new(),
                offset: 0,
            }),
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    async fn get(&self, path: &str) -> Result<Value, Error> {
        let target = format!("{}{}", self.origin, path);
        for _ in 0..4 {
            let mut request = self
                .http
                .get(&target)
                .header("Referer", "https://ippure.com/")
                .header("Origin", "https://ippure.com")
                .header("User-Agent", "Mozilla/5.0");
            let (key, offset) = {
                let state = self.state.lock().await;
                (state.key.clone(), state.offset)
            };
            if !key.is_empty() {
                let now = chrono::Utc::now().timestamp_millis() + offset;
                let message = format!("GET-{target}--{now}");
                let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
                    .map_err(|_| Error::new("signature-failed"))?;
                mac.update(message.as_bytes());
                request = request.header("x-k", &key).header(
                    "x-t",
                    format!("{now}-{}", hex::encode(mac.finalize().into_bytes())),
                );
            }
            let response = request.send().await.map_err(|err| Error::transport(&err))?;
            if let Some(issued) = response
                .headers()
                .get("x-k")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
            {
                let server_time = response
                    .headers()
                    .get("x-t")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<i64>().ok())
                    .ok_or_else(|| Error::new("signature-failed"))?;
                let mut state = self.state.lock().await;
                state.key = issued.to_string();
                state.offset = server_time - chrono::Utc::now().timestamp_millis();
                continue;
            }
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                let mut error = Error::http(status);
                error.retry_after = retry_after(response.headers());
                if let Ok(body) = response.text().await {
                    error.detail = body.trim().chars().take(200).collect();
                }
                return Err(error);
            }
            let payload: Value = match response.json().await {
                Ok(payload) => payload,
                Err(err) => {
                    let mut error = Error::new("invalid-json");
                    error.detail = err.to_string().chars().take(200).collect();
                    return Err(error);
                }
            };
            let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let data = payload.get("data").cloned().unwrap_or(Value::Null);
            if ok && data.is_null() && path.starts_with("/api/info/asn/botclass/") {
                return Ok(Value::Object(Map::new()));
            }
            if !ok || data.is_null() {
                let mut error = Error::new(payload_failure(&payload));
                error.detail = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect();
                return Err(error);
            }
            return Ok(data);
        }
        Err(Error::new("signature-failed"))
    }

    pub async fn query(&self, target: &str) -> Result<IppureResult, Error> {
        let ip: std::net::IpAddr = target.parse().map_err(|_| Error::new("request-failed"))?;
        if ip.is_ipv6() {
            return Err(Error::new("unsupported-ipv6"));
        }
        let basic = self.get(&format!("/api/info/ip-basic/{target}")).await?;
        let risk = self.get(&format!("/api/info/ip-risk/{target}")).await?;
        let asn_number = basic
            .pointer("/asn/number")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if asn_number < 1.0 {
            return Err(Error::new("incomplete-data"));
        }
        let bot = self
            .get(&format!("/api/info/asn/botclass/{}", asn_number as i64))
            .await;
        let (bot, bot_error) = match bot {
            Ok(value) => (Some(value), None),
            Err(err) => (None, Some(err)),
        };
        let mut result = normalize(target, &basic, &risk, bot.as_ref())?;
        match bot_error {
            Some(err) if err.status == Some(404) => {
                result.traffic_ratio_status = "no-data".into();
            }
            Some(err) => {
                result.traffic_ratio_status = "query-failed".into();
                result.traffic_ratio_error = err.code;
            }
            None if result.human_percent.is_some() && result.bot_percent.is_some() => {
                result.traffic_ratio_status = "available".into();
            }
            None => result.traffic_ratio_status = "no-data".into(),
        }
        Ok(result)
    }
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = chrono::DateTime::parse_from_rfc2822(raw)
        .ok()?
        .with_timezone(&chrono::Utc);
    let wait = at.signed_duration_since(chrono::Utc::now());
    Some(wait.to_std().unwrap_or(Duration::ZERO))
}

fn classify_transport(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "TIMEOUT".into();
    }
    let message = err.to_string().to_ascii_lowercase();
    if message.contains("certificate") || message.contains("tls") {
        "TLS_ERROR".into()
    } else if message.contains("dns") || message.contains("lookup") {
        "DNS_ERROR".into()
    } else if message.contains("connection reset") {
        "CONNECTION_RESET".into()
    } else {
        "NETWORK_ERROR".into()
    }
}

fn payload_failure(payload: &Value) -> &'static str {
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    if message.contains("quota") || message.contains("exhausted") {
        "upstream-quota"
    } else {
        "upstream-refused"
    }
}

fn percentage(source: &Value, key: &str) -> Result<f64, Error> {
    let value = source
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| Error::new("invalid-percentage"))?;
    if !(0.0..=100.0).contains(&value) {
        return Err(Error::new("invalid-percentage"));
    }
    Ok(value)
}

fn round2(value: f64) -> f64 {
    ((value * 100.0) + 0.5) as i64 as f64 / 100.0
}

fn is_ascii_letters(value: &str) -> bool {
    value.chars().all(|c| c.is_ascii_alphabetic())
}

fn label_for(score: f64) -> &'static str {
    for (limit, label) in [
        (15.0, "极度纯净"),
        (25.0, "纯净"),
        (40.0, "中性"),
        (50.0, "轻度风险"),
        (70.0, "中度风险"),
        (100.0, "极度风险"),
    ] {
        if score <= limit {
            return label;
        }
    }
    "极度风险"
}

fn normalize(
    target: &str,
    basic: &Value,
    risk: &Value,
    bot: Option<&Value>,
) -> Result<IppureResult, Error> {
    let ip = basic.get("ip").and_then(Value::as_str).unwrap_or("");
    let parsed: std::net::IpAddr = ip.parse().map_err(|_| Error::new("ip-mismatch"))?;
    let target_ip: std::net::IpAddr = target.parse().map_err(|_| Error::new("ip-mismatch"))?;
    if parsed != target_ip {
        return Err(Error::new("ip-mismatch"));
    }
    let organization = basic
        .pointer("/asn/organization")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let asn_type = basic
        .pointer("/asn/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let is_broadcast = basic
        .pointer("/traits/is_broadcast")
        .and_then(Value::as_bool)
        .ok_or_else(|| Error::new("incomplete-data"))?;
    let asn_number = basic
        .pointer("/asn/number")
        .and_then(Value::as_f64)
        .filter(|number| *number >= 1.0)
        .ok_or_else(|| Error::new("incomplete-data"))?;
    if organization.is_empty() || asn_type.is_empty() {
        return Err(Error::new("incomplete-data"));
    }
    let score = percentage(risk, "risk_score")?;
    let mut attributes = vec![crate::ipcheck::network_type_label(&asn_type).to_string()];
    if attributes[0].is_empty() {
        attributes[0] = "类型未知".into();
    }
    let statistics = bot.and_then(|bot| {
        let human = bot.get("human").and_then(Value::as_f64).unwrap_or(0.0);
        let bot_value = bot.get("bot").and_then(Value::as_f64).unwrap_or(0.0);
        if human == 0.0 && bot_value == 0.0 {
            return None;
        }
        if !(0.0..=100.0).contains(&human) || !(0.0..=100.0).contains(&bot_value) {
            return None;
        }
        Some((human, bot_value))
    });
    if asn_type == "business" && statistics.is_some_and(|(human, _)| human > 50.0) {
        attributes.push("商业用途".into());
    }
    let mut result = IppureResult {
        ip: ip.to_string(),
        asn: format!("AS{}", asn_number as i64),
        asn_organization: organization,
        source: if is_broadcast { "广播IP" } else { "原生IP" }.into(),
        attributes,
        score,
        label: label_for(score).into(),
        ..Default::default()
    };
    if let Some((human, bot_value)) = statistics {
        result.human_percent = Some(round2(human));
        result.bot_percent = Some(round2(bot_value));
    }
    if let Some(country) = basic.get("country").and_then(Value::as_str) {
        if country.len() == 2 && is_ascii_letters(country) {
            result.country = country.to_ascii_uppercase();
        }
    }
    Ok(result)
}

/// ASN bot-class statistics cache shared by all lookups.
pub struct AsnCache {
    entries: Mutex<std::collections::HashMap<i64, (Option<Value>, std::time::Instant)>>,
}

impl Default for AsnCache {
    fn default() -> Self {
        AsnCache {
            entries: Mutex::new(std::collections::HashMap::new()),
        }
    }
}

impl AsnCache {
    pub async fn get(&self, asn: i64) -> Option<Value> {
        self.entries
            .lock()
            .await
            .get(&asn)
            .filter(|(_, at)| at.elapsed() < Duration::from_secs(6 * 3600))
            .and_then(|(value, _)| value.clone())
    }

    pub async fn put(&self, asn: i64, value: Option<Value>) {
        self.entries
            .lock()
            .await
            .insert(asn, (value, std::time::Instant::now()));
    }
}

pub fn shared_client() -> Arc<IppureClient> {
    Arc::new(IppureClient::from_env())
}

pub fn result_json(result: &IppureResult) -> Value {
    serde_json::to_value(result).unwrap_or(json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_failure_distinguishes_daily_quota() {
        let quota = json!({"ok": false, "message": "The quota is exhausted, come back tomorrow"});
        assert_eq!(payload_failure(&quota), "upstream-quota");
        let refused = json!({"ok": false});
        assert_eq!(payload_failure(&refused), "upstream-refused");
    }

    #[test]
    fn parses_retry_after_seconds_and_http_date() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "120".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(120)));
        let future = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc2822();
        headers.insert("retry-after", future.parse().unwrap());
        let wait = retry_after(&headers).expect("http-date");
        assert!(wait > Duration::from_secs(3600), "{wait:?}");
        assert!(wait <= Duration::from_secs(7300), "{wait:?}");
        headers.insert(
            "retry-after",
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::ZERO));
        headers.insert("retry-after", "not-a-date".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
    }
}
