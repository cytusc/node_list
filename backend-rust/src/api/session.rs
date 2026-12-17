//! Signed session cookie.
//!
//! The PHP API used server-side file sessions. A single-process Rust API can
//! sign the state instead: the cookie carries `{v, exp}` and an HMAC. The key
//! is generated per process, so restarting the API invalidates every session,
//! which matches the operational expectation of "restart = logged out" without
//! writing session files.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use hmac::{Hmac, Mac};
use rand::RngCore;
use sha2::Sha256;

const COOKIE_NAME: &str = "node_explorer_session";
pub const SESSION_SECONDS: u64 = 28800;

pub struct SessionSigner {
    key: [u8; 32],
}

impl SessionSigner {
    pub fn new() -> Self {
        let mut key = [0u8; 32];
        rand::rng().fill_bytes(&mut key);
        SessionSigner { key }
    }

    fn mac(&self, payload: &[u8]) -> Vec<u8> {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("hmac key");
        mac.update(payload);
        mac.finalize().into_bytes().to_vec()
    }

    pub fn issue(&self, version: &str) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let payload = format!(
            "{{\"v\":\"{}\",\"exp\":{}}}",
            version.replace('\\', "\\\\").replace('"', "\\\""),
            now + SESSION_SECONDS
        );
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(self.mac(&payload.as_bytes().to_vec()));
        format!("{encoded}.{signature}")
    }

    pub fn verify(&self, value: &str, version: &str) -> bool {
        let Some((encoded, signature)) = value.split_once('.') else {
            return false;
        };
        let Ok(payload) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded) else {
            return false;
        };
        let Ok(signature) = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(signature)
        else {
            return false;
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("hmac key");
        mac.update(&payload);
        if mac.verify_slice(&signature).is_err() {
            return false;
        }
        let Ok(text) = std::str::from_utf8(&payload) else {
            return false;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else {
            return false;
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let expires = json
            .get("exp")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let session_version = json
            .get("v")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        expires > now && session_version == version
    }
}

impl Default for SessionSigner {
    fn default() -> Self {
        Self::new()
    }
}

pub fn cookie_name() -> &'static str {
    COOKIE_NAME
}

/// Extracts the session value from a `Cookie` header, taking the first match
/// like PHP's cookie parser.
pub fn cookie_value(cookies: &[String]) -> Option<String> {
    for header in cookies {
        for pair in header.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if name == COOKIE_NAME {
                return Some(value.trim_matches('"').to_string());
            }
        }
    }
    None
}

pub fn set_cookie(value: &str, secure: bool, max_age: Option<Duration>) -> String {
    let mut cookie = format!("{COOKIE_NAME}={value}; Path=/; HttpOnly; SameSite=Strict");
    if let Some(age) = max_age {
        cookie.push_str(&format!("; Max-Age={}", age.as_secs()));
    }
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_rejects_forgery() {
        let signer = SessionSigner::new();
        let value = signer.issue("version-1");
        assert!(signer.verify(&value, "version-1"));
        assert!(!signer.verify(&value, "version-2"));
        assert!(!signer.verify(&format!("{value}x"), "version-1"));
        let other = SessionSigner::new();
        assert!(!other.verify(&value, "version-1"));
    }

    #[test]
    fn parses_cookie_header() {
        let value = cookie_value(&["a=1; node_explorer_session=abc.def; b=2".to_string()]);
        assert_eq!(value.as_deref(), Some("abc.def"));
    }
}
