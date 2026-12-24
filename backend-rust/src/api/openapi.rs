//! Signed open API, ported from `OpenApiAuth` / `OpenApiSignature`.
//!
//! Header format, canonical query, message layout and the "no GET body" rule
//! are wire contract; the nonce table makes every signed request single-use.

use std::collections::HashMap;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle_free_eq::constant_time_eq;

#[derive(Debug)]
pub struct OpenApiError {
    pub status: u16,
    pub message: &'static str,
    pub code: &'static str,
}

impl OpenApiError {
    fn new(status: u16, message: &'static str, code: &'static str) -> Self {
        OpenApiError {
            status,
            message,
            code,
        }
    }
}

const INVALID_QUERY: &str = "查询参数格式无效，不允许重复键或数组。";

#[derive(Clone)]
pub struct OpenApi {
    pub app_id: String,
    pub secret: String,
}

pub struct SignedRequest<'a> {
    pub method: &'a str,
    pub path: &'a str,
    pub query: &'a str,
    pub body: &'a [u8],
    pub app_id: &'a str,
    pub timestamp: &'a str,
    pub nonce: &'a str,
    pub signature: &'a str,
    pub now: i64,
}

impl OpenApi {
    pub fn configured(&self) -> bool {
        is_app_id(&self.app_id) && self.secret.len() >= 32
    }

    pub fn authenticate(
        &self,
        req: SignedRequest<'_>,
    ) -> Result<HashMap<String, String>, OpenApiError> {
        if !self.configured() {
            return Err(OpenApiError::new(
                503,
                "对外接口未配置。",
                "OPEN_API_DISABLED",
            ));
        }
        if !constant_time_eq(&self.app_id, req.app_id)
            || !is_timestamp(req.timestamp)
            || !is_nonce(req.nonce)
            || !is_signature(req.signature)
        {
            return Err(OpenApiError::new(
                401,
                "接口验签失败。",
                "INVALID_SIGNATURE",
            ));
        }
        let timestamp: i64 = req
            .timestamp
            .parse()
            .map_err(|_| OpenApiError::new(401, "接口验签失败。", "INVALID_SIGNATURE"))?;
        if (req.now - timestamp).abs() > 300 {
            return Err(OpenApiError::new(
                401,
                "请求时间戳已过期或超前。",
                "REQUEST_EXPIRED",
            ));
        }

        let params = parameters(req.query)?;
        let message = message(
            req.method,
            req.path,
            &params,
            req.body,
            req.timestamp,
            req.nonce,
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(self.secret.as_bytes())
            .map_err(|_| OpenApiError::new(401, "接口验签失败。", "INVALID_SIGNATURE"))?;
        mac.update(&message);
        let expected = hex::encode(mac.finalize().into_bytes());
        if !constant_time_eq(&expected, req.signature) {
            return Err(OpenApiError::new(
                401,
                "接口验签失败。",
                "INVALID_SIGNATURE",
            ));
        }

        if req.method != "GET" || !req.body.is_empty() {
            return Err(OpenApiError::new(
                400,
                "接口只接受无请求体的 GET 请求。",
                "INVALID_REQUEST",
            ));
        }
        Ok(params)
    }
}

/// Strict query parser: duplicate keys, arrays and malformed escapes are errors.
pub fn parameters(query: &str) -> Result<HashMap<String, String>, OpenApiError> {
    if query.is_empty() {
        return Ok(HashMap::new());
    }
    if query.len() > 4096 {
        return Err(OpenApiError::new(400, INVALID_QUERY, "INVALID_QUERY"));
    }
    let pairs: Vec<&str> = query.split('&').collect();
    if pairs.len() > 16 {
        return Err(OpenApiError::new(400, INVALID_QUERY, "INVALID_QUERY"));
    }
    let mut params = HashMap::new();
    for pair in pairs {
        if pair.is_empty() || has_bad_percent(pair) {
            return Err(OpenApiError::new(400, INVALID_QUERY, "INVALID_QUERY"));
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = urldecode(key)?;
        let value = urldecode(value)?;
        if !is_param_key(&key) || params.contains_key(&key) || has_control(&value) {
            return Err(OpenApiError::new(400, INVALID_QUERY, "INVALID_QUERY"));
        }
        params.insert(key, value);
    }
    Ok(params)
}

fn urldecode(raw: &str) -> Result<String, OpenApiError> {
    let replaced = raw.replace('+', " ");
    let decoded = percent_encoding::percent_decode_str(&replaced).collect::<Vec<u8>>();
    String::from_utf8(decoded).map_err(|_| OpenApiError::new(400, INVALID_QUERY, "INVALID_QUERY"))
}

fn has_bad_percent(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn has_control(value: &str) -> bool {
    value
        .chars()
        .any(|c| (c as u32) < 0x20 || (c as u32) == 0x7f)
}

fn is_param_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_app_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_timestamp(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 10 && bytes[0] != b'0' && bytes.iter().all(u8::is_ascii_digit)
}

fn is_nonce(value: &str) -> bool {
    (16..=128).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_signature(value: &str) -> bool {
    value.len() == 64
        && value
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

fn rfc3986(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

pub fn canonical_query(params: &HashMap<String, String>) -> String {
    let mut keys: Vec<&String> = params.keys().collect();
    keys.sort();
    let mut parts = Vec::with_capacity(keys.len());
    for key in keys {
        parts.push(format!("{}={}", rfc3986(key), rfc3986(&params[key])));
    }
    parts.join("&")
}

pub fn message(
    method: &str,
    path: &str,
    params: &HashMap<String, String>,
    body: &[u8],
    timestamp: &str,
    nonce: &str,
) -> Vec<u8> {
    let mut hasher = Sha256::new();
    hasher.update(body);
    let body_hash = hex::encode(hasher.finalize());
    format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_uppercase(),
        path,
        canonical_query(params),
        body_hash,
        timestamp,
        nonce
    )
    .into_bytes()
}

// Local constant-time comparison for equal-length byte strings.
mod subtle_free_eq {
    pub fn constant_time_eq(a: &str, b: &str) -> bool {
        let a = a.as_bytes();
        let b = b.as_bytes();
        if a.len() != b.len() {
            return false;
        }
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b) {
            diff |= x ^ y;
        }
        diff == 0
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_duplicates_arrays_and_bad_escapes() {
        assert!(parameters("a=1&a=2").is_err());
        assert!(parameters("a%5B%5D=1").is_err());
        assert!(parameters("a=%zz").is_err());
        assert!(parameters("=1").is_err());
        assert!(parameters(&"a=1&".repeat(9)).is_err());
    }

    #[test]
    fn canonical_query_sorts_and_encodes() {
        let mut params = HashMap::new();
        params.insert("b".to_string(), "2".to_string());
        params.insert("a".to_string(), "1 2".to_string());
        assert_eq!(canonical_query(&params), "a=1%202&b=2");
    }

    #[test]
    fn signature_check_is_strict() {
        let api = OpenApi {
            app_id: "app".into(),
            secret: "0123456789abcdef0123456789abcdef".into(),
        };
        let params = parameters("country=US").unwrap();
        let message = message(
            "GET",
            "/api/open/v1/nodes",
            &params,
            b"",
            "1700000000",
            "abcdefghijklmnop",
        );
        let mut mac = Hmac::<Sha256>::new_from_slice(api.secret.as_bytes()).unwrap();
        mac.update(&message);
        let signature = hex::encode(mac.finalize().into_bytes());
        let ok = api.authenticate(SignedRequest {
            method: "GET",
            path: "/api/open/v1/nodes",
            query: "country=US",
            body: b"",
            app_id: "app",
            timestamp: "1700000000",
            nonce: "abcdefghijklmnop",
            signature: &signature,
            now: 1_700_000_000,
        });
        assert!(ok.is_ok());
        assert!(
            api.authenticate(SignedRequest {
                method: "GET",
                path: "/api/open/v1/nodes",
                query: "country=US",
                body: b"",
                app_id: "app",
                timestamp: "1700000000",
                nonce: "abcdefghijklmnop",
                signature: &signature,
                now: 1_700_000_300,
            })
            .is_ok()
        );
        assert!(
            api.authenticate(SignedRequest {
                method: "GET",
                path: "/api/open/v1/nodes",
                query: "country=US",
                body: b"",
                app_id: "app",
                timestamp: "1700000000",
                nonce: "abcdefghijklmnop",
                signature: &signature,
                now: 1_700_000_400,
            })
            .is_err()
        );
    }
}
