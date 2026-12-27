//! IPFinal client and risk normalisation.
//!
//! `ipfinal.com` is a Vue SPA backed by `api.ipfinal.com/api`. A report needs
//! a browser-like client/session header pair plus a proof-of-work answer taken
//! from `/api/pow` (`428` hands out a fresh challenge). Successful bodies are
//! AES-256-GCM encrypted with a key derived from that challenge
//! (`SHA-256("aes:" + challenge)`), laid out as `iv(12) || ciphertext || tag(16)`.
//! The upstream is behind Cloudflare and rejects direct datacenter access, so
//! in production every request is forwarded through an exit carrier.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{SecondsFormat, Utc};
use rand::RngCore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{Error, IppureResult, label_for, retry_after, round2};

const CLIENT_HEADER: &str = "ip-risk-client";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_POW_RETRIES: usize = 2;
const MAX_POW_DIFFICULTY: u32 = 30;
const POW_TIMEOUT: Duration = Duration::from_secs(8);

/// One risk-factor vote summary from IPFinal (`hit` out of `total` sources).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpFinalFactor {
    pub key: String,
    pub hit: i64,
    pub total: i64,
}

/// IPFinal-specific findings kept next to the normalised primary fields.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpFinalDetail {
    /// IPFinal purity score: 0-100, higher is cleaner.
    pub purity: f64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub level: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub band: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ip_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_native: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub human_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub usage_type: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub company_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub factors: Vec<IpFinalFactor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blacklists: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checked_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub query_mode: String,
}

#[derive(Clone, Debug)]
pub struct IpFinalResult {
    /// Normalised into the shared risk shape so one model drives the UI.
    pub risk: IppureResult,
    pub detail: IpFinalDetail,
}

struct PowChallenge {
    challenge: String,
    difficulty: u32,
}

pub struct IpFinalClient {
    origin: String,
    site: String,
    session: String,
    http: reqwest::Client,
}

impl IpFinalClient {
    pub fn from_env() -> Self {
        let origin = crate::config::var("IPFINAL_ORIGIN")
            .unwrap_or_else(|| "https://api.ipfinal.com/api".into());
        let site = crate::config::var("IPFINAL_SITE_ORIGIN")
            .unwrap_or_else(|| "https://ipfinal.com".into());
        Self::with_site(&origin, &site)
    }

    pub fn new(origin: &str) -> Self {
        Self::with_site(origin, "https://ipfinal.com")
    }

    fn with_site(origin: &str, site: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self::with_http(origin, site, http)
    }

    pub fn with_http(origin: &str, site: &str, http: reqwest::Client) -> Self {
        IpFinalClient {
            origin: origin.trim_end_matches('/').to_string(),
            site: site.trim_end_matches('/').to_string(),
            session: new_session(),
            http,
        }
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    pub fn site_origin(&self) -> &str {
        &self.site
    }

    /// Same upstream and session headers without a proxy client, used when the
    /// direct fallback is explicitly enabled.
    pub fn unproxied(&self) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self::with_http(&self.origin, &self.site, http)
    }

    fn request(&self, url: &str, pow: Option<(&str, &str)>) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .get(url)
            .header("x-client", CLIENT_HEADER)
            .header("ip-session", &self.session)
            .header("Origin", &self.site)
            .header("Referer", format!("{}/", self.site))
            .header("Accept", "*/*")
            .header("User-Agent", USER_AGENT);
        if let Some((challenge, nonce)) = pow {
            request = request
                .header("x-pow-challenge", challenge)
                .header("x-pow-nonce", nonce);
        }
        request
    }

    async fn fetch_pow(&self) -> Result<PowChallenge, Error> {
        let url = format!("{}/pow", self.origin);
        let response = self
            .request(&url, None)
            .send()
            .await
            .map_err(|err| Error::transport(&err))?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let mut error = Error::http(status);
            error.retry_after = retry_after(response.headers());
            if let Ok(body) = response.text().await {
                error.detail = body.trim().chars().take(200).collect();
            }
            return Err(error);
        }
        let payload: Value = response.json().await.map_err(|err| {
            let mut error = Error::new("pow-failed");
            error.detail = err.to_string().chars().take(200).collect();
            error
        })?;
        let data = payload.get("data").unwrap_or(&payload);
        parse_pow(data).ok_or_else(|| {
            let mut error = Error::new("pow-failed");
            error.detail = payload.to_string().chars().take(200).collect();
            error
        })
    }

    pub async fn query(&self, target: &str) -> Result<IpFinalResult, Error> {
        let ip: IpAddr = target.parse().map_err(|_| Error::new("request-failed"))?;
        let target = ip.to_string();
        let mut pow = self.fetch_pow().await?;
        let url = format!("{}/report/{}", self.origin, target);
        for _ in 0..=MAX_POW_RETRIES {
            let Some(nonce) = solve_pow(&pow.challenge, pow.difficulty) else {
                return Err(Error::new("pow-failed"));
            };
            let response = self
                .request(&url, Some((&pow.challenge, &nonce)))
                .send()
                .await
                .map_err(|err| Error::transport(&err))?;
            let status = response.status().as_u16();
            if status == 428 {
                let body = response
                    .bytes()
                    .await
                    .map_err(|err| Error::transport(&err))?;
                let payload: Value =
                    serde_json::from_slice(&body).map_err(|_| Error::new("pow-failed"))?;
                let fresh = payload
                    .get("pow")
                    .or_else(|| payload.pointer("/data/pow"))
                    .unwrap_or(&payload);
                pow = parse_pow(fresh).ok_or_else(|| Error::new("pow-failed"))?;
                continue;
            }
            if !(200..300).contains(&status) {
                let mut error = Error::http(status);
                error.retry_after = retry_after(response.headers());
                if let Ok(body) = response.text().await {
                    error.detail = body.trim().chars().take(200).collect();
                }
                return Err(error);
            }
            let encrypted_header = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(|value| value.to_ascii_lowercase().contains("x-ipf-enc"))
                .unwrap_or(false);
            let body = response
                .bytes()
                .await
                .map_err(|err| Error::transport(&err))?;
            let plain = if encrypted_header || !looks_like_json(&body) {
                decrypt(&pow.challenge, &body)?
            } else {
                body.to_vec()
            };
            let payload: Value = serde_json::from_slice(&plain).map_err(|err| {
                let mut error = Error::new("invalid-json");
                error.detail = err.to_string().chars().take(200).collect();
                error
            })?;
            let ok = payload.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let data = payload.get("data").cloned().unwrap_or(Value::Null);
            if !ok || data.is_null() {
                let mut error = Error::new(failure_code(&payload));
                error.detail = error_message(&payload).chars().take(200).collect();
                return Err(error);
            }
            let checked_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
            return normalize(&target, &data, &checked_at);
        }
        Err(Error::new("pow-failed"))
    }
}

fn new_session() -> String {
    let mut bytes = [0u8; 12];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn parse_pow(value: &Value) -> Option<PowChallenge> {
    let challenge = value.get("challenge").and_then(Value::as_str)?.trim();
    if challenge.is_empty() {
        return None;
    }
    let difficulty = match value.get("difficulty") {
        Some(Value::Number(number)) => number.as_u64()?,
        Some(Value::String(text)) => text.trim().parse::<u64>().ok()?,
        None => 10,
        _ => return None,
    };
    if difficulty > u64::from(MAX_POW_DIFFICULTY) {
        return None;
    }
    Some(PowChallenge {
        challenge: challenge.to_string(),
        difficulty: difficulty as u32,
    })
}

/// Finds a nonce whose `sha256("<challenge>:<nonce>")` starts with
/// `difficulty` zero bits.
fn solve_pow(challenge: &str, difficulty: u32) -> Option<String> {
    if difficulty > MAX_POW_DIFFICULTY {
        return None;
    }
    let prefix = format!("{challenge}:");
    let deadline = Instant::now() + POW_TIMEOUT;
    let mut nonce: u64 = 0;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(prefix.as_bytes());
        hasher.update(nonce.to_string().as_bytes());
        let digest = hasher.finalize();
        if leading_zero_bits(&digest) >= difficulty {
            return Some(nonce.to_string());
        }
        nonce += 1;
        if nonce & 0x3ff == 0 && Instant::now() >= deadline {
            return None;
        }
    }
}

fn leading_zero_bits(bytes: &[u8]) -> u32 {
    let mut bits = 0;
    for byte in bytes {
        if *byte == 0 {
            bits += 8;
        } else {
            return bits + byte.leading_zeros();
        }
    }
    bits
}

fn looks_like_json(body: &[u8]) -> bool {
    body.iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|byte| *byte == b'{')
}

/// Decrypts `iv(12) || ciphertext || tag(16)` with AES-256-GCM where the key
/// is `SHA-256("aes:" + challenge)` and no AAD is authenticated.
fn decrypt(challenge: &str, body: &[u8]) -> Result<Vec<u8>, Error> {
    if body.len() < 12 + 16 {
        return Err(Error::new("decrypt-failed"));
    }
    let key_bytes = Sha256::digest(format!("aes:{challenge}").as_bytes());
    let unbound =
        UnboundKey::new(&AES_256_GCM, &key_bytes).map_err(|_| Error::new("decrypt-failed"))?;
    let key = LessSafeKey::new(unbound);
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&body[..12]);
    let mut ciphertext = body[12..].to_vec();
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(iv),
            Aad::empty(),
            &mut ciphertext,
        )
        .map_err(|_| Error::new("decrypt-failed"))?;
    Ok(plaintext.to_vec())
}

fn error_message(payload: &Value) -> String {
    for key in ["error", "message", "msg"] {
        if let Some(text) = payload.get(key).and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

fn failure_code(payload: &Value) -> &'static str {
    let message = error_message(payload).to_ascii_lowercase();
    if message.contains("quota") || message.contains("exhausted") {
        "upstream-quota"
    } else {
        "upstream-refused"
    }
}

/// Maps IPFinal's `ipType` vocabulary onto the shared network kinds.
fn ip_type_kind(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "residential" | "isp" | "broadband" | "cable" | "dsl" | "fixed line isp" => "isp",
        "hosting" | "datacenter" | "data center" | "cloud" | "server" | "idc" => "hosting",
        "business" | "commercial" | "enterprise" | "company" => "business",
        "mobile" | "cellular" | "mobile isp" => "mobile",
        "education" | "university" | "school" => "education",
        "government" | "gov" => "government",
        "banking" | "financial" => "banking",
        "organization" | "organisation" | "org" | "non-profit" | "nonprofit" => "organization",
        "military" | "mil" => "military",
        "library" => "library",
        "cdn" => "cdn",
        "spider" | "crawler" | "search engine" => "spider",
        "reserved" | "bogon" | "private" => "reserved",
        _ => "",
    }
}

fn count(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Bool(flag)) => i64::from(*flag),
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

fn normalize(target: &str, data: &Value, checked_at: &str) -> Result<IpFinalResult, Error> {
    let ip = data.get("ip").and_then(Value::as_str).unwrap_or("");
    let parsed: IpAddr = ip.parse().map_err(|_| Error::new("ip-mismatch"))?;
    let target_ip: IpAddr = target.parse().map_err(|_| Error::new("ip-mismatch"))?;
    if parsed != target_ip {
        return Err(Error::new("ip-mismatch"));
    }
    let network = data.get("network").cloned().unwrap_or(Value::Null);
    let asn_number = match network.get("asn") {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.trim().trim_start_matches("AS").parse::<f64>().ok(),
        _ => None,
    }
    .filter(|number| *number >= 1.0)
    .ok_or_else(|| Error::new("incomplete-data"))?;
    let asn_organization = ["asOrg", "company", "isp"]
        .iter()
        .find_map(|key| network.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let purity = data
        .pointer("/score/total")
        .and_then(Value::as_f64)
        .filter(|value| (0.0..=100.0).contains(value))
        .ok_or_else(|| Error::new("incomplete-data"))?;
    let raw_ip_type = data
        .get("ipType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let usage_type = network
        .get("usageType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let company_type = network
        .get("companyType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let as_type = network
        .get("asType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let mut kind = ip_type_kind(&raw_ip_type);
    if kind.is_empty() {
        kind = crate::ipcheck::network_type(&raw_ip_type);
    }
    if kind.is_empty() || kind == "other" {
        let fallback = crate::ipcheck::network_type(&as_type);
        kind = if fallback.is_empty() || fallback == "other" {
            crate::ipcheck::network_type(&usage_type)
        } else {
            fallback
        };
    }
    if kind.is_empty() {
        kind = "other";
    }
    let type_label = crate::ipcheck::network_type_label(kind);
    let attributes = vec![if type_label.is_empty() {
        "类型未知".to_string()
    } else {
        type_label.to_string()
    }];
    let is_native = data.get("isNative").and_then(Value::as_bool);
    let human_ratio = data
        .get("humanRatio")
        .and_then(Value::as_f64)
        .filter(|value| (0.0..=100.0).contains(value));
    let mut country = String::new();
    if let Some(code) = data.pointer("/geo/countryCode").and_then(Value::as_str) {
        let code = code.trim();
        if code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()) {
            country = code.to_ascii_uppercase();
        }
    }
    // IPFinal purity is "higher is cleaner"; the shared risk coefficient is
    // "lower is cleaner", so store the complement.
    let score = round2((100.0 - purity).clamp(0.0, 100.0));
    let mut risk = IppureResult {
        ip: ip.to_string(),
        asn: format!("AS{}", asn_number as i64),
        asn_organization,
        source: match is_native {
            Some(true) => "原生IP".into(),
            Some(false) => "广播IP".into(),
            None => String::new(),
        },
        attributes,
        score,
        label: label_for(score).into(),
        traffic_ratio_status: if human_ratio.is_some() {
            "available".into()
        } else {
            "no-data".into()
        },
        country,
        ..Default::default()
    };
    if let Some(human) = human_ratio {
        let human = round2(human.clamp(0.0, 100.0));
        risk.human_percent = Some(human);
        risk.bot_percent = Some(round2((100.0 - human).clamp(0.0, 100.0)));
    }
    let mut factors = Vec::new();
    if let Some(map) = data.get("factors").and_then(Value::as_object) {
        for (key, factor) in map {
            let hit = count(factor.get("hit"));
            let total = count(factor.get("total"));
            if hit > 0 && total > 0 {
                factors.push(IpFinalFactor {
                    key: key.clone(),
                    hit,
                    total,
                });
            }
        }
    }
    factors.sort_by(|a, b| b.hit.cmp(&a.hit).then_with(|| a.key.cmp(&b.key)));
    let mut blacklists: Vec<String> = data
        .get("blacklists")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| item.get("listed").and_then(Value::as_bool) == Some(true))
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    blacklists.sort();
    blacklists.dedup();
    let updated_at = match data.get("updatedAt") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => String::new(),
    };
    let detail = IpFinalDetail {
        purity: round2(purity),
        level: data
            .pointer("/score/level")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        band: data
            .pointer("/score/band")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        ip_type: raw_ip_type,
        is_native,
        human_ratio: human_ratio.map(round2),
        usage_type,
        company_type,
        factors,
        blacklists,
        updated_at,
        checked_at: checked_at.to_string(),
        query_mode: String::new(),
    };
    Ok(IpFinalResult { risk, detail })
}

/// Shared client factory mirroring [`super::shared_client`].
pub fn shared_client() -> Arc<IpFinalClient> {
    Arc::new(IpFinalClient::from_env())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_report() -> Value {
        json!({
            "ip": "180.245.19.235",
            "geo": {"countryCode": "ID"},
            "network": {
                "asn": "7713",
                "asOrg": "PT Telekomunikasi Indonesia",
                "asType": "isp",
                "usageType": "Fixed Line ISP",
                "companyType": "isp"
            },
            "ipType": "residential",
            "isNative": true,
            "humanRatio": 86.370498,
            "factors": {
                "proxy": {"hit": 1, "total": 5},
                "vpn": {"hit": 0, "total": 3},
                "abuse": {"hit": 1, "total": 5},
                "spam": {"hit": 1, "total": 1}
            },
            "blacklists": [
                {"name": "Spamhaus DROP", "listed": true},
                {"name": "Firehol", "listed": false},
                {"name": "myip.ms", "listed": true}
            ],
            "updatedAt": "2026-12-27T02:52:47.566Z",
            "score": {"total": 53, "band": "low", "level": "低风险"}
        })
    }

    #[test]
    fn pow_nonce_satisfies_leading_zero_bits() {
        let nonce = solve_pow("challenge-abc", 10).expect("pow");
        let digest = Sha256::digest(format!("challenge-abc:{nonce}").as_bytes());
        assert!(leading_zero_bits(&digest) >= 10);
        assert_eq!(solve_pow("challenge-abc", 0).as_deref(), Some("0"));
        assert!(solve_pow("challenge-abc", MAX_POW_DIFFICULTY + 1).is_none());
    }

    #[test]
    fn decrypts_ring_aes_gcm_envelope() {
        let challenge = "chal-1";
        let plain = br#"{"ok":true,"data":{"ip":"1.1.1.1"}}"#;
        let key_bytes = Sha256::digest(format!("aes:{challenge}").as_bytes());
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key_bytes).unwrap());
        let iv = [9u8; 12];
        let mut sealed = plain.to_vec();
        key.seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut sealed)
            .unwrap();
        let mut body = iv.to_vec();
        body.extend_from_slice(&sealed);
        assert_eq!(decrypt(challenge, &body).unwrap(), plain);
        assert_eq!(decrypt("other", &body).unwrap_err().code, "decrypt-failed");
        assert_eq!(
            decrypt(challenge, &body[..10]).unwrap_err().code,
            "decrypt-failed"
        );
    }

    #[test]
    fn normalizes_sample_report_into_shared_risk_shape() {
        let result = normalize("180.245.19.235", &sample_report(), "2026-12-27T03:00:00Z").unwrap();
        let risk = &result.risk;
        assert_eq!(risk.ip, "180.245.19.235");
        assert_eq!(risk.asn, "AS7713");
        assert_eq!(risk.asn_organization, "PT Telekomunikasi Indonesia");
        assert_eq!(risk.source, "原生IP");
        assert_eq!(risk.attributes, vec!["住宅IP".to_string()]);
        // 100 - 53 = 47 under the "lower is cleaner" shared scale.
        assert_eq!(risk.score, 47.0);
        assert_eq!(risk.label, "轻度风险");
        assert_eq!(risk.human_percent, Some(86.37));
        assert_eq!(risk.bot_percent, Some(13.63));
        assert_eq!(risk.traffic_ratio_status, "available");
        assert_eq!(risk.country, "ID");
        let detail = &result.detail;
        assert_eq!(detail.purity, 53.0);
        assert_eq!(detail.level, "低风险");
        assert_eq!(detail.band, "low");
        assert_eq!(detail.ip_type, "residential");
        assert_eq!(detail.is_native, Some(true));
        assert_eq!(detail.human_ratio, Some(86.37));
        assert_eq!(detail.checked_at, "2026-12-27T03:00:00Z");
        assert_eq!(
            detail
                .factors
                .iter()
                .map(|f| f.key.as_str())
                .collect::<Vec<_>>(),
            vec!["abuse", "proxy", "spam"]
        );
        assert_eq!(detail.blacklists, vec!["Spamhaus DROP", "myip.ms"]);
    }

    #[test]
    fn rejects_mismatched_ip_and_unknown_type_falls_back_to_asn() {
        let mut report = sample_report();
        report["ip"] = json!("180.245.19.236");
        assert_eq!(
            normalize("180.245.19.235", &report, "").unwrap_err().code,
            "ip-mismatch"
        );
        let mut report = sample_report();
        report["ipType"] = json!("something-new");
        report["network"]["asType"] = json!("hosting");
        let result = normalize("180.245.19.235", &report, "").unwrap();
        assert_eq!(result.risk.attributes, vec!["机房IP".to_string()]);
        let mut report = sample_report();
        report.as_object_mut().unwrap().remove("score");
        assert_eq!(
            normalize("180.245.19.235", &report, "").unwrap_err().code,
            "incomplete-data"
        );
    }

    async fn read_head(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    async fn write_response(
        stream: &mut tokio::net::TcpStream,
        status: &str,
        content_type: &str,
        body: &[u8],
    ) {
        use tokio::io::AsyncWriteExt;
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(body).await;
        let _ = stream.shutdown().await;
    }

    fn encrypt_for_test(challenge: &str, plain: &[u8]) -> Vec<u8> {
        let key_bytes = Sha256::digest(format!("aes:{challenge}").as_bytes());
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key_bytes).unwrap());
        let iv = [7u8; 12];
        let mut sealed = plain.to_vec();
        key.seal_in_place_append_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut sealed)
            .unwrap();
        let mut body = iv.to_vec();
        body.extend_from_slice(&sealed);
        body
    }

    #[tokio::test]
    async fn query_solves_pow_retries_428_and_decrypts_report() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let head = read_head(&mut stream).await;
                let lower = head.to_ascii_lowercase();
                assert!(lower.contains("x-client: ip-risk-client"), "{head}");
                assert!(lower.contains("origin: https://ipfinal.com"), "{head}");
                assert!(lower.contains("referer: https://ipfinal.com/"), "{head}");
                let line = head.lines().next().unwrap_or("").to_string();
                if line.starts_with("GET /pow ") {
                    let body = json!({"ok": true, "data": {"challenge": "chal-one", "difficulty": 4, "ttl": 600}});
                    write_response(
                        &mut stream,
                        "200 OK",
                        "application/json",
                        body.to_string().as_bytes(),
                    )
                    .await;
                } else if line.starts_with("GET /report/180.245.19.235 ") {
                    let pow_two = "x-pow-challenge: chal-two";
                    if lower.contains(pow_two) {
                        let nonce = header_value(&head, "x-pow-nonce");
                        assert!(lower.contains("ip-session: "));
                        let digest = Sha256::digest(format!("chal-two:{nonce}").as_bytes());
                        assert!(leading_zero_bits(&digest) >= 4, "bad nonce {nonce}");
                        let payload = json!({"ok": true, "data": sample_report()});
                        let body = encrypt_for_test("chal-two", payload.to_string().as_bytes());
                        write_response(&mut stream, "200 OK", "application/x-ipf-enc", &body).await;
                    } else {
                        assert!(lower.contains("x-pow-challenge: chal-one"), "{head}");
                        let body = json!({"ok": false, "error": "PoW 答案错误，请重新计算", "pow": {"challenge": "chal-two", "difficulty": 4, "ttl": 600}});
                        write_response(
                            &mut stream,
                            "428 Precondition Required",
                            "application/json",
                            body.to_string().as_bytes(),
                        )
                        .await;
                    }
                } else {
                    write_response(&mut stream, "404 Not Found", "text/plain", b"").await;
                }
                seen.push(head);
            }
            seen
        });
        let client = IpFinalClient::new(&format!("http://{addr}"));
        assert_eq!(client.session.len(), 24);
        let result = client.query("180.245.19.235").await.unwrap();
        assert_eq!(result.risk.score, 47.0);
        assert_eq!(result.detail.purity, 53.0);
        let requests = server.await.unwrap();
        assert_eq!(requests.len(), 3);
        assert!(
            requests[2]
                .to_ascii_lowercase()
                .contains("x-pow-challenge: chal-two")
        );
    }

    fn header_value(head: &str, name: &str) -> String {
        head.lines()
            .find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.trim()
                    .eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_string())
            })
            .unwrap_or_default()
    }
}
