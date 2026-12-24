//! Environment handling shared by all binaries.
//!
//! The Go services used `runtimeenv.LoadEnv(root)` and the PHP API relied on
//! Compose-injected variables. Both read the same `.env`, so this module keeps
//! one loader with the same precedence: real process environment wins, then
//! `<root>/.env`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

static FILE_ENV: OnceLock<HashMap<String, String>> = OnceLock::new();

pub fn root() -> PathBuf {
    if let Ok(value) = std::env::var("NODE_EXPLORER_ROOT") {
        if !value.is_empty() {
            return PathBuf::from(value);
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    // Running from the crate directory (tests, IDE) must still find the shared
    // converter, public assets and .env at the repository root.
    for candidate in cwd.ancestors() {
        if candidate
            .join("services")
            .join("node-source-converter")
            .join("converter.mjs")
            .exists()
        {
            return candidate.to_path_buf();
        }
    }
    cwd
}

fn file_env() -> &'static HashMap<String, String> {
    FILE_ENV.get_or_init(|| {
        let path = root().join(".env");
        let mut map = HashMap::new();
        let Ok(text) = std::fs::read_to_string(&path) else {
            return map;
        };
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let key = key.trim();
            if key.is_empty() {
                continue;
            }
            let mut value = value.trim().to_string();
            if ((value.starts_with('\'') && value.ends_with('\''))
                || (value.starts_with('"') && value.ends_with('"')))
                && value.len() >= 2
            {
                value = value[1..value.len() - 1].to_string();
            }
            map.insert(key.to_string(), value);
        }
        map
    })
}

pub fn var(key: &str) -> Option<String> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Some(value),
        _ => file_env()
            .get(key)
            .filter(|value| !value.is_empty())
            .cloned(),
    }
}

pub fn env(key: &str, default: &str) -> String {
    var(key).unwrap_or_else(|| default.to_string())
}

pub fn env_flag(key: &str, default: bool) -> bool {
    match var(key) {
        Some(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        None => default,
    }
}

pub fn env_num(key: &str, default: i64, low: i64, high: i64) -> Result<i64, String> {
    match var(key) {
        None => Ok(default),
        Some(raw) => {
            let value: i64 = raw.trim().parse().map_err(|_| format!("invalid {key}"))?;
            if value < low || value > high {
                return Err(format!("invalid {key}"));
            }
            Ok(value)
        }
    }
}

pub fn env_f64(key: &str, default: f64) -> f64 {
    var(key)
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(default)
}
