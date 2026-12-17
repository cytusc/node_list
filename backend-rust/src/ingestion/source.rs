//! `node-source` service: fetches subscription sources and publishes batches.
//!
//! Publication stays transactional and identity-stable. Sources that return an
//! incomplete or empty round are reported, never published.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::convert::{Converter, digest};
use super::publicproxy::{self, DEFINITIONS};
use super::repo::{self, SaveOutcome};
use crate::store::{self, PgPool, PgSettings};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportKind {
    Complete,
    Partial,
    Rejected,
}

impl From<SaveOutcome> for ImportKind {
    fn from(outcome: SaveOutcome) -> Self {
        match outcome {
            SaveOutcome::Complete => Self::Complete,
            SaveOutcome::Partial => Self::Partial,
            SaveOutcome::Rejected => Self::Rejected,
        }
    }
}

struct State {
    client: Mutex<tokio_postgres::Client>,
    pool: Arc<PgPool>,
    converter: Converter,
    warnings: Mutex<HashMap<String, bool>>,
}

impl State {
    async fn heartbeat(&self) -> Result<(), String> {
        let warnings = self.warnings.lock().await;
        let failed = warnings.values().filter(|failed| **failed).count();
        let warning = if failed > 0 {
            format!("{failed} source(s) require attention")
        } else {
            String::new()
        };
        repo::heartbeat(&*self.client.lock().await, &warning, true).await
    }

    async fn report(&self, source: &str, failed: bool) {
        self.warnings
            .lock()
            .await
            .insert(source.to_string(), failed);
    }

    async fn heavy_slot(&self) -> Result<tokio_postgres::Client, String> {
        let deadline = Instant::now() + Duration::from_secs(600);
        loop {
            match self.pool.acquire_heavy("node-source-convert").await? {
                Some(client) => return Ok(client),
                None if Instant::now() >= deadline => {
                    return Err("heavy task slot busy for 10m".into());
                }
                None => tokio::time::sleep(Duration::from_secs(5)).await,
            }
        }
    }

    async fn import_request(&self, source: &str, request: &Value) -> Result<ImportKind, String> {
        // The converter is the biggest transient memory consumer in the
        // source service. Hold the cross-process slot only for the conversion,
        // so a liveness/exit batch and a Node conversion never overlap on 2C2G.
        let digest = digest(request)?;
        if let Some(outcome) = repo::unchanged(&*self.client.lock().await, source, &digest).await? {
            return Ok(ImportKind::from(outcome));
        }
        let heavy = self.heavy_slot().await?;
        let conversion = self.converter.convert(request).await;
        drop(heavy);
        let conversion = conversion?;
        let mut client = self.client.lock().await;
        match repo::save(&mut client, source, &digest, &conversion).await {
            Ok(SaveOutcome::Complete) => Ok(ImportKind::Complete),
            Ok(SaveOutcome::Partial) => Ok(ImportKind::Partial),
            Ok(SaveOutcome::Rejected) => Ok(ImportKind::Rejected),
            Err(err) => Err(err),
        }
    }

    async fn import_text(&self, source: &str, text: &str) -> Result<ImportKind, String> {
        self.import_request(source, &json!({"text": text})).await
    }

    async fn import_items(&self, source: &str, items: Vec<Value>) -> Result<ImportKind, String> {
        self.import_request(source, &json!({"items": items})).await
    }
}

fn ticker(interval: Duration) -> Duration {
    if interval < Duration::from_secs(60) {
        Duration::from_secs(60)
    } else {
        interval
    }
}

fn env_seconds(key: &str, default: u64) -> Duration {
    Duration::from_secs(
        crate::config::var(key)
            .and_then(|raw| raw.parse().ok())
            .unwrap_or(default)
            .max(30),
    )
}

async fn refresh_public(
    state: Arc<State>,
    definition: publicproxy::Definition,
    interval: Duration,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap_or_default();
    loop {
        let result = async {
            let items = publicproxy::fetch(&client, definition).await?;
            let count = items.len();
            if state.import_items(definition.name, items).await? != ImportKind::Complete {
                return Err("source converted incompletely; previous members retained".into());
            }
            tracing::info!(
                source = definition.name,
                nodes = count,
                "public proxy source imported"
            );
            Ok::<(), String>(())
        }
        .await;
        state.report(definition.name, result.is_err()).await;
        if let Err(err) = result {
            tracing::warn!(source = definition.name, error = %err, "public proxy refresh failed");
        }
        let _ = state.heartbeat().await;
        tokio::time::sleep(interval).await;
    }
}

struct FileStamp {
    modified: Option<SystemTime>,
    size: u64,
}

fn stamp(path: &PathBuf) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        size: meta.len(),
    })
}

async fn stable_file(path: &PathBuf) -> Result<Vec<u8>, String> {
    let before = stamp(path).ok_or_else(|| "source file unavailable".to_string())?;
    let raw = tokio::fs::read(path)
        .await
        .map_err(|_| "source file exceeds limit or read failed".to_string())?;
    if raw.len() > super::convert::MAX_INPUT {
        return Err("source file exceeds limit or read failed".into());
    }
    let after = stamp(path).ok_or_else(|| "source file unavailable".to_string())?;
    if before.size != after.size || before.modified != after.modified {
        return Err("source file changed during read".into());
    }
    Ok(raw)
}

async fn watch_file(state: Arc<State>, source: String, path: PathBuf, sweep: Duration) {
    let mut last: Option<(Option<SystemTime>, u64)> = None;
    loop {
        if let Some(current) = stamp(&path) {
            let key = (current.modified, current.size);
            if last.as_ref() != Some(&key) {
                // A quiet window keeps a half-written export from being published.
                tokio::time::sleep(Duration::from_secs(5)).await;
                if stamp(&path).map(|s| (s.modified, s.size)) != Some(key) {
                    let _ = state.heartbeat().await;
                    tokio::time::sleep(sweep).await;
                    continue;
                }
                let result = async {
                    let raw = stable_file(&path).await?;
                    let text = String::from_utf8_lossy(&raw).to_string();
                    state.import_text(&source, &text).await
                }
                .await;
                match result {
                    Ok(kind) => {
                        last = Some(key);
                        state.report(&source, kind != ImportKind::Complete).await;
                        tracing::info!(source, "subscription file imported");
                    }
                    Err(err) => {
                        state.report(&source, true).await;
                        tracing::warn!(source, error = %err, "subscription file import failed");
                    }
                }
                let _ = state.heartbeat().await;
            }
        }
        tokio::time::sleep(sweep).await;
    }
}

async fn fetch_subscription(address: &str) -> Result<String, String> {
    let parsed = url::Url::parse(address).map_err(|_| "invalid subscription URL".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("invalid subscription URL".into());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|_| "subscription request failed".to_string())?;
    let response = client
        .get(parsed)
        .send()
        .await
        .map_err(|_| "subscription request failed".to_string())?;
    if !response.status().is_success() {
        return Err("subscription HTTP failure".into());
    }
    let raw = response
        .bytes()
        .await
        .map_err(|_| "subscription read failed or exceeds limit".to_string())?;
    if raw.len() > super::convert::MAX_INPUT {
        return Err("subscription read failed or exceeds limit".into());
    }
    Ok(String::from_utf8_lossy(&raw).to_string())
}

async fn poll_subscription(state: Arc<State>, source: String, address: String, interval: Duration) {
    loop {
        let result = async {
            let text = fetch_subscription(&address).await?;
            state.import_text(&source, &text).await
        }
        .await;
        state
            .report(&source, !matches!(result, Ok(ImportKind::Complete)))
            .await;
        if let Err(err) = &result {
            tracing::warn!(source, error = %err, "subscription refresh failed");
        }
        let _ = state.heartbeat().await;
        tokio::time::sleep(interval).await;
    }
}

// ---- Qilan panel -------------------------------------------------------

const QILAN_BASE: &str = "https://www.qilan.de";
const QILAN_PAGE_SIZE: i64 = 200;
const QILAN_MAX_PAGES: i64 = 60;

async fn load_qilan_session(
    state: &State,
    session: &str,
    session_file: &str,
) -> Result<String, String> {
    if let Some((stored, _)) =
        store::load_setting(&state.pool, store::QILAN_SESSION_SETTING).await?
    {
        if !stored.trim().is_empty() {
            return Ok(stored.trim().to_string());
        }
    }
    if !session.trim().is_empty() {
        return Ok(session.trim().to_string());
    }
    if session_file.is_empty() {
        return Err("Configure QILAN_SESSION or QILAN_SESSION_FILE".into());
    }
    let raw = std::fs::read_to_string(session_file)
        .map_err(|_| "Qilan session file is missing or empty".to_string())?;
    if raw.trim().is_empty() {
        return Err("Qilan session file is missing or empty".into());
    }
    Ok(raw.trim().to_string())
}

async fn qilan_page(
    client: &reqwest::Client,
    page: i64,
    session: &str,
    user_agent: &str,
) -> Result<(Option<i64>, Vec<Value>), String> {
    let response = client
        .get(format!("{QILAN_BASE}/api/nodes"))
        .query(&[
            ("page", page.to_string()),
            ("limit", QILAN_PAGE_SIZE.to_string()),
        ])
        .header("Accept", "application/json")
        .header("Referer", format!("{QILAN_BASE}/"))
        .header("User-Agent", user_agent)
        .header("Cookie", format!("session={session}"))
        .send()
        .await
        .map_err(|_| "Qilan request failed".to_string())?;
    if response.status().as_u16() == 403 {
        return Err("Qilan rejected the session cookie (HTTP 403)".into());
    }
    if !response.status().is_success() {
        return Err(format!(
            "Qilan request failed (HTTP {})",
            response.status().as_u16()
        ));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "Qilan returned an invalid node page".to_string())?;
    let total = body.get("total").and_then(Value::as_i64);
    let data = body
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| "Qilan returned an invalid node page".to_string())?;
    Ok((total, data))
}

async fn fetch_qilan(
    client: &reqwest::Client,
    session: &str,
    user_agent: &str,
) -> Result<Vec<Value>, String> {
    let mut unique: BTreeMap<String, Value> = BTreeMap::new();
    let mut total: Option<i64> = None;
    let mut received = 0i64;
    for page in 1..=QILAN_MAX_PAGES {
        let (page_total, items) = qilan_page(client, page, session, user_agent).await?;
        if let Some(page_total) = page_total {
            total = Some(page_total);
        }
        if items.is_empty() && total.is_some_and(|total| received < total) {
            return Err("Qilan returned an incomplete node page set".into());
        }
        let mut usable = false;
        received += items.len() as i64;
        for item in &items {
            let link = item
                .get("link")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if !link.is_empty() {
                usable = true;
            }
            let id = item.get("id").cloned().unwrap_or(Value::Null);
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = if name.is_empty() {
                format!("Qilan {id}")
            } else {
                name
            };
            let key = format!("{id}:{link}");
            let entry = unique
                .entry(key)
                .or_insert_with(|| json!({"name": name, "rawLink": link}));
            let _ = entry;
        }
        if !usable && !items.is_empty() {
            return Err(
                "Qilan session rejected: nodes returned without share links (stale session?)"
                    .into(),
            );
        }
        if items.len() < QILAN_PAGE_SIZE as usize {
            break;
        }
        if total.is_some_and(|total| received >= total) {
            break;
        }
        if page == QILAN_MAX_PAGES {
            return Err(format!("Qilan pagination exceeded {QILAN_MAX_PAGES} pages"));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    if let Some(total) = total {
        let tolerance = ((total as f64 * 0.05) as i64).max(5);
        if total - received > tolerance {
            return Err(format!(
                "Qilan returned an incomplete node page set ({received}/{total}); incomplete fetch discarded"
            ));
        }
    }
    if unique.is_empty() {
        return Err("Qilan returned no usable nodes".into());
    }
    Ok(unique.into_values().collect())
}

async fn poll_qilan(
    state: Arc<State>,
    session: String,
    session_file: String,
    user_agent: String,
    interval: Duration,
) {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap_or_default();
    loop {
        let result = async {
            let session = load_qilan_session(&state, &session, &session_file).await?;
            let items = fetch_qilan(&client, &session, &user_agent).await?;
            state.import_items("qilan", items).await
        }
        .await;
        state
            .report("qilan", !matches!(result, Ok(ImportKind::Complete)))
            .await;
        if let Err(err) = &result {
            tracing::warn!(error = %err, "Qilan refresh failed");
        }
        let _ = state.heartbeat().await;
        tokio::time::sleep(interval).await;
    }
}

pub async fn run() -> Result<(), String> {
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    let client = pool.settings().dedicated("node-source").await?;
    let locked: bool = client
        .query_one(
            "SELECT pg_try_advisory_lock(hashtext(current_schema()),hashtext('node-explorer-service:source-ingest'))",
            &[],
        )
        .await
        .map_err(|err| format!("advisory lock: {err}"))?
        .get(0);
    if !locked {
        return Err("source-ingest already running".into());
    }
    store::ensure_schema(&pool).await?;
    client
        .batch_execute(repo::SCHEMA_SQL)
        .await
        .map_err(|err| format!("ingest schema: {err}"))?;

    let state = Arc::new(State {
        client: Mutex::new(client),
        pool,
        converter: Converter::default(),
        warnings: Mutex::new(HashMap::new()),
    });
    // Fail fast when the converter is unavailable instead of publishing nothing.
    state
        .converter
        .convert(&super::convert::empty_request())
        .await
        .map_err(|_| "source converter unavailable".to_string())?;
    state.heartbeat().await?;

    let enabled: Vec<String> = crate::config::env(
        "SOURCE_PROVIDERS",
        "subs-check,proxio-all,Jakee-http,xyzs996-all,fmw86-socks5,fmw86-http",
    )
    .split(',')
    .map(|name| name.trim().to_ascii_lowercase())
    .filter(|name| !name.is_empty())
    .collect();
    for name in &enabled {
        if !matches!(name.as_str(), "none" | "subs-check" | "qilan")
            && !DEFINITIONS
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(name))
        {
            return Err("SOURCE_PROVIDERS contains an unknown source".into());
        }
    }
    let subscriptions = crate::config::var("SOURCE_SUBSCRIPTIONS").unwrap_or_default();
    let mut configured: Vec<String> = DEFINITIONS
        .iter()
        .filter(|entry| {
            enabled
                .iter()
                .any(|name| entry.name.eq_ignore_ascii_case(name))
        })
        .map(|entry| entry.name.to_string())
        .collect();
    if enabled.iter().any(|name| name == "subs-check") {
        configured.extend(["subs-check-yaml".into(), "subs-check-uri".into()]);
    }
    if enabled.iter().any(|name| name == "qilan") {
        configured.push("qilan".into());
    }
    configured.extend(
        subscriptions
            .lines()
            .enumerate()
            .filter_map(|(index, address)| {
                (!address.trim().is_empty()).then(|| format!("subscription-{}", index + 1))
            }),
    );
    state.client.lock().await.execute(
        "UPDATE node_explorer_source_snapshots SET enabled=(source=ANY($1::text[])) WHERE enabled IS DISTINCT FROM (source=ANY($1::text[]))",
        &[&configured]
    ).await.map_err(|err| format!("source enablement: {err}"))?;

    let refresh = env_seconds("PUBLIC_PROXY_REFRESH_INTERVAL_SECONDS", 7200);
    for definition in DEFINITIONS {
        if enabled
            .iter()
            .any(|name| name.eq_ignore_ascii_case(definition.name))
        {
            tokio::spawn(refresh_public(state.clone(), definition, ticker(refresh)));
        }
    }

    if enabled.iter().any(|name| name == "subs-check") {
        let dir = crate::config::env(
            "SUBS_CHECK_DIR",
            &crate::config::root()
                .join("data")
                .join("sub")
                .to_string_lossy(),
        );
        for (source, path) in [
            (
                "subs-check-yaml",
                PathBuf::from(&dir).join("output").join("all.yaml"),
            ),
            (
                "subs-check-uri",
                PathBuf::from(&dir).join("output").join("base64.txt"),
            ),
        ] {
            tokio::spawn(watch_file(
                state.clone(),
                source.into(),
                path,
                Duration::from_secs(120),
            ));
        }
    }

    if enabled.iter().any(|name| name == "qilan") {
        tokio::spawn(poll_qilan(
            state.clone(),
            crate::config::env("QILAN_SESSION", ""),
            crate::config::env("QILAN_SESSION_FILE", "/data/qilan/session.txt"),
            crate::config::env("QILAN_USER_AGENT", "Mozilla/5.0"),
            env_seconds("QILAN_REFRESH_INTERVAL_SECONDS", 900),
        ));
    }

    for (index, address) in subscriptions.lines().enumerate() {
        let address = address.trim();
        if address.is_empty() {
            continue;
        }
        tokio::spawn(poll_subscription(
            state.clone(),
            format!("subscription-{}", index + 1),
            address.to_string(),
            ticker(refresh),
        ));
    }

    let started = Instant::now();
    let mut last_beat = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_secs(15)).await;
        if last_beat.elapsed() >= Duration::from_secs(15) {
            if let Err(err) = state.heartbeat().await {
                tracing::error!(error = %err, "source heartbeat failed");
                return Err(err);
            }
            last_beat = Instant::now();
        }
        if started.elapsed() > Duration::from_secs(60 * 60 * 24 * 365 * 20) {
            return Ok(());
        }
    }
}
