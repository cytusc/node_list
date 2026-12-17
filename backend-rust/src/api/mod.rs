//! HTTP surface: same paths, status codes and bodies as the PHP API.
//!
//! Everything that is not `/api/*` is the built frontend, served from
//! `public/`. The SPA routes `/`, `/services` and `/login` map to `index.html`;
//! unknown files fall back to the Go `http.FileServer` 404 body.

pub mod country;
pub mod ipclass;
pub mod openapi;
pub mod presenter;
pub mod results;
pub mod session;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::Response;
use axum::routing::{any, get, post};
use chrono::Utc;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::store::{self, PgPool, PgSettings};
use openapi::{OpenApi, SignedRequest};
use session::SessionSigner;

#[derive(Clone)]
pub struct ApiConfig {
    pub listen: String,
    pub username: String,
    pub password_hash: String,
    pub session_version: String,
    pub configured: bool,
    pub cookie_secure: bool,
    pub limits: results::Limits,
    pub open: OpenApi,
    pub static_dir: PathBuf,
    pub results_cache_ms: u64,
}

impl ApiConfig {
    pub fn from_env() -> Self {
        let username = crate::config::env("AUTH_USERNAME", "");
        let password_hash = crate::config::env("AUTH_PASSWORD_HASH", "");
        let configured = !username.is_empty() && is_bcrypt_hash(&password_hash);
        let mut hasher = Sha256::new();
        hasher.update(username.as_bytes());
        hasher.update(b"\0");
        hasher.update(password_hash.as_bytes());
        let session_version = hex::encode(hasher.finalize());
        ApiConfig {
            listen: crate::config::env(
                "API_LISTEN",
                &format!(
                    "http://{}:{}",
                    crate::config::env("API_HOST", "127.0.0.1"),
                    crate::config::env("API_PORT", "3001")
                ),
            ),
            username,
            password_hash,
            session_version,
            configured,
            cookie_secure: crate::config::env_flag("AUTH_COOKIE_SECURE", true),
            limits: results::Limits {
                default_limit: crate::config::var("API_DEFAULT_LIMIT")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(50),
                max_limit: crate::config::var("API_MAX_LIMIT")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(200),
                voting_version: crate::config::var("IPCHECK_VOTING_VERSION")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(i64::from(crate::ipcheck::VOTING_VERSION)),
            },
            open: OpenApi {
                app_id: crate::config::env("OPEN_API_APP_ID", ""),
                secret: crate::config::env("OPEN_API_SECRET", ""),
            },
            static_dir: PathBuf::from(crate::config::env(
                "PUBLIC_DIR",
                &crate::config::root().join("public").to_string_lossy(),
            )),
            // The result view is read far more often than the probe services
            // update it. A short shared cache keeps a low-spec host from
            // re-reading the whole facts view on every UI request. Five
            // seconds preserves UI freshness while making P95 page loads hit
            // the cached snapshot instead of a cold 2–3k-row facts read.
            results_cache_ms: crate::config::var("RESULTS_CACHE_MS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(5000u64),
        }
    }
}

fn is_bcrypt_hash(hash: &str) -> bool {
    hash.len() == 60
        && ["$2a$", "$2b$", "$2y$"]
            .iter()
            .any(|prefix| hash.starts_with(prefix))
}

struct LoginLimiter {
    state: Mutex<HashMap<String, (u64, u32)>>,
}

impl LoginLimiter {
    fn new() -> Self {
        LoginLimiter {
            state: Mutex::new(HashMap::new()),
        }
    }

    /// Fixed 15-minute window, 10 attempts per IP, incrementing on every
    /// attempt (including successful ones), exactly like `Auth::allowLogin`.
    fn allow(&self, ip: &str, now: u64) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        if state.len() > 4096 {
            state.retain(|_, (until, _)| *until > now);
        }
        let entry = state.entry(ip.to_string()).or_insert((now + 900, 0));
        if entry.0 <= now {
            *entry = (now + 900, 0);
        }
        let allowed = entry.1 < 10;
        entry.1 += 1;
        allowed
    }
}

pub struct AppState {
    pool: Arc<PgPool>,
    cfg: ApiConfig,
    session: SessionSigner,
    login: LoginLimiter,
    last_heartbeat: Mutex<Option<Instant>>,
    facts: Mutex<Option<(Instant, Arc<Vec<results::Row>>)>>,
}

impl AppState {
    async fn facts(&self) -> Result<Arc<Vec<results::Row>>, String> {
        let ttl = Duration::from_millis(self.cfg.results_cache_ms);
        if ttl > Duration::ZERO {
            if let Ok(cache) = self.facts.lock() {
                if let Some((at, rows)) = cache.as_ref() {
                    if at.elapsed() < ttl {
                        return Ok(rows.clone());
                    }
                }
            }
        }
        let conn = self.pool.get().await?;
        let rows = Arc::new(store::load_facts(&conn).await?);
        if ttl > Duration::ZERO {
            if let Ok(mut cache) = self.facts.lock() {
                *cache = Some((Instant::now(), rows.clone()));
            }
        }
        Ok(rows)
    }

    async fn beat_if_due(&self) {
        let due = {
            let Ok(last) = self.last_heartbeat.lock() else {
                return;
            };
            last.map(|at| at.elapsed() >= Duration::from_secs(15))
                .unwrap_or(true)
        };
        if !due {
            return;
        }
        if let Ok(mut last) = self.last_heartbeat.lock() {
            *last = Some(Instant::now());
        }
        if let Err(err) = store::heartbeat(&self.pool, "api").await {
            tracing::warn!(error = %err, "heartbeat write failed");
        }
    }
}

fn payload(status: StatusCode, body: &Value, no_store: bool) -> Response {
    let mut bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    bytes.push(b'\n');
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8");
    if no_store {
        builder = builder.header(header::CACHE_CONTROL, "no-store");
    }
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

fn error_response(status: StatusCode, message: &str, code: &str, no_store: bool) -> Response {
    let mut body = Map::new();
    if !code.is_empty() {
        body.insert("code".into(), Value::String(code.into()));
    }
    body.insert("error".into(), Value::String(message.into()));
    payload(status, &Value::Object(body), no_store)
}

fn read_failed() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "节点数据暂时无法读取，请稍后刷新重试。",
        "READ_FAILED",
        true,
    )
}

fn unauthenticated() -> Response {
    error_response(
        StatusCode::UNAUTHORIZED,
        "请先登录。",
        "UNAUTHENTICATED",
        true,
    )
}

fn cookie_headers(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(str::to_string)
        .collect()
}

fn authenticated(state: &AppState, headers: &HeaderMap) -> bool {
    if !state.cfg.configured {
        return false;
    }
    let Some(value) = session::cookie_value(&cookie_headers(headers)) else {
        return false;
    };
    state.session.verify(&value, &state.cfg.session_version)
}

fn application_header(headers: &HeaderMap) -> bool {
    headers
        .get("x-node-explorer")
        .and_then(|value| value.to_str().ok())
        == Some("1")
}

/// Query/form parsing: first value wins, `+` is a space, malformed escapes are
/// tolerated the way PHP's `urldecode` tolerates them.
fn parse_form(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if raw.is_empty() {
        return map;
    }
    for pair in raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = decode_component(key);
        if map.contains_key(&key) {
            continue;
        }
        map.insert(key, decode_component(value));
    }
    map
}

fn json_form(bytes: &[u8]) -> HashMap<String, String> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .map(|object| {
            object
                .into_iter()
                .filter_map(|(key, value)| {
                    let text = match value {
                        serde_json::Value::String(text) => text,
                        serde_json::Value::Number(number) => number.to_string(),
                        serde_json::Value::Bool(flag) => flag.to_string(),
                        _ => return None,
                    };
                    Some((key, text))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn decode_component(raw: &str) -> String {
    percent_encoding::percent_decode_str(&raw.replace('+', " "))
        .decode_utf8_lossy()
        .to_string()
}

struct ParsedRequest {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    form: HashMap<String, String>,
    body: Vec<u8>,
}

async fn request_bytes(req: Request) -> Result<ParsedRequest, Response> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 2 * 1024 * 1024)
        .await
        .map_err(|_| error_response(StatusCode::BAD_REQUEST, "请求体无效。", "", true))?;
    let form = if bytes.is_empty() {
        HashMap::new()
    } else if parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("application/json"))
    {
        json_form(&bytes)
    } else {
        parse_form(&String::from_utf8_lossy(&bytes))
    };
    Ok(ParsedRequest {
        method: parts.method,
        uri: parts.uri,
        headers: parts.headers,
        form,
        body: bytes.to_vec(),
    })
}

async fn health() -> Response {
    payload(StatusCode::OK, &json!({"status": "ok"}), false)
}

async fn auth_session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    payload(
        StatusCode::OK,
        &json!({
            "authenticated": authenticated(&state, &headers),
            "configured": state.cfg.configured,
        }),
        true,
    )
}

async fn login(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_string())
        .unwrap_or_else(|| "unknown".into());
    let parsed = match request_bytes(req).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let headers = parsed.headers;
    let form = parsed.form;
    if !application_header(&headers) {
        return error_response(StatusCode::FORBIDDEN, "请求来源无效。", "", true);
    }
    if !state.cfg.configured {
        return error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            "管理员尚未配置登录账号，请完成服务端登录配置。",
            "",
            true,
        );
    }
    let now = Utc::now().timestamp().max(0) as u64;
    if !state.login.allow(&peer_ip, now) {
        return error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "登录尝试过于频繁，请 15 分钟后再试。",
            "",
            true,
        );
    }
    let username = form.get("username").cloned().unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    let valid_password = !password.is_empty()
        && password.len() <= 1024
        && password_matches(&password, &state.cfg.password_hash);
    if username != state.cfg.username || !valid_password {
        return error_response(StatusCode::UNAUTHORIZED, "账号或密码错误。", "", true);
    }
    let token = state.session.issue(&state.cfg.session_version);
    let cookie = session::set_cookie(&token, state.cfg.cookie_secure, None);
    let mut response = payload(StatusCode::OK, &json!({"authenticated": true}), true);
    if let Ok(value) = cookie.parse() {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

fn password_matches(password: &str, hash: &str) -> bool {
    if bcrypt::verify(password, hash).unwrap_or(false) {
        return true;
    }
    // PHP writes `$2y$`; some bcrypt implementations only accept `$2b$`.
    if let Some(rest) = hash.strip_prefix("$2y$") {
        return bcrypt::verify(password, &format!("$2b${rest}")).unwrap_or(false);
    }
    false
}

async fn logout(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let headers = match request_bytes(req).await {
        Ok(parsed) => parsed.headers,
        Err(response) => return response,
    };
    if !application_header(&headers) {
        return error_response(StatusCode::FORBIDDEN, "请求来源无效。", "", true);
    }
    let cookie = session::set_cookie("", state.cfg.cookie_secure, Some(Duration::from_secs(0)));
    let mut response = payload(StatusCode::OK, &json!({"authenticated": false}), true);
    if let Ok(value) = cookie.parse() {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

async fn results(State(state): State<Arc<AppState>>, headers: HeaderMap, uri: Uri) -> Response {
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    let params = parse_form(uri.query().unwrap_or(""));
    let query = match results::parse_query(&params, &state.cfg.limits) {
        Ok(query) => query,
        Err(_) => {
            return error_response(StatusCode::BAD_REQUEST, results::INVALID_MESSAGE, "", true);
        }
    };
    state.beat_if_due().await;

    let now = Utc::now();
    let voting = state.cfg.limits.voting_version;
    let rows = match state.facts().await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::error!(error = %err, "live results query failed");
            return read_failed();
        }
    };
    let (page_rows, total, page, limit) = results::resolve_page(&rows, query.as_ref(), now, voting);
    let identities: Vec<String> = page_rows.iter().map(|row| row.identity.clone()).collect();
    let payloads = match store::load_payloads_for(&state.pool, &identities).await {
        Ok(payloads) => payloads,
        Err(err) => {
            tracing::error!(error = %err, "live results payload query failed");
            return read_failed();
        }
    };
    let body = results::build_body(&rows, &page_rows, &payloads, total, page, limit);
    payload(StatusCode::OK, &body, true)
}

async fn services(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    state.beat_if_due().await;
    match store::load_services(&state.pool).await {
        Ok(body) => payload(StatusCode::OK, &body, true),
        Err(err) => {
            tracing::warn!(error = %err, "service monitor read failed");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "服务监控暂时无法读取，请稍后重试。",
                "MONITOR_UNAVAILABLE",
                true,
            )
        }
    }
}

/// Accept either the bare `session` cookie value or a pasted Cookie header.
/// Qilan's session token is used as `Cookie: session=<value>` by the source
/// service, so only that one cookie is kept.
fn normalize_qilan_session(raw: &str) -> Result<String, String> {
    let mut value = raw.trim().to_string();
    if value.is_empty() {
        return Err("请粘贴 Qilan 的 session Cookie。".into());
    }
    if !value.is_ascii() {
        return Err("Cookie 包含无效字符。".into());
    }
    if value.len() > 4096 {
        return Err("Cookie 内容过长。".into());
    }
    if value.len() >= 7 && value.as_bytes()[..7].eq_ignore_ascii_case(b"cookie:") {
        value = value[7..].trim().to_string();
    }
    let looks_like_cookie_header = value.contains(';')
        || value.to_ascii_lowercase().starts_with("session=")
        || (value.contains('=') && !value.ends_with('='));
    if looks_like_cookie_header {
        let mut found = None;
        for part in value.split(';') {
            let Some((name, token)) = part.split_once('=') else {
                continue;
            };
            if name.trim().eq_ignore_ascii_case("session") {
                let token = token.trim().trim_matches('"').trim();
                if !token.is_empty() {
                    found = Some(token.to_string());
                }
                break;
            }
        }
        value = found.ok_or_else(|| "粘贴的 Cookie 中没有 session 字段。".to_string())?;
    }
    if value.len() >= 8 && value.as_bytes()[..8].eq_ignore_ascii_case(b"session=") {
        value = value[8..].trim().to_string();
    }
    value = value.trim_matches('"').trim().to_string();
    if value.is_empty() {
        return Err("请粘贴 Qilan 的 session Cookie。".into());
    }
    if value.len() > 4096 {
        return Err("Cookie 内容过长。".into());
    }
    if value
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == ';')
    {
        return Err("Cookie 包含无效字符。".into());
    }
    Ok(value)
}

async fn qilan_settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    match store::load_setting(&state.pool, store::QILAN_SESSION_SETTING).await {
        Ok(Some((_, updated_at))) => payload(
            StatusCode::OK,
            &json!({
                "configured": true,
                "updatedAt": updated_at.to_rfc3339(),
                "source": "settings",
            }),
            true,
        ),
        Ok(None) => payload(
            StatusCode::OK,
            &json!({"configured": false, "updatedAt": null, "source": "server"}),
            true,
        ),
        Err(err) => {
            tracing::error!(error = %err, "qilan settings read failed");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "设置暂时无法读取，请稍后重试。",
                "SETTINGS_UNAVAILABLE",
                true,
            )
        }
    }
}

async fn update_qilan_settings(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let parsed = match request_bytes(req).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let headers = parsed.headers;
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    if !application_header(&headers) {
        return error_response(StatusCode::FORBIDDEN, "请求来源无效。", "", true);
    }
    let raw = parsed.form.get("session").cloned().unwrap_or_default();
    let session = match normalize_qilan_session(&raw) {
        Ok(session) => session,
        Err(message) => return error_response(StatusCode::BAD_REQUEST, &message, "", true),
    };
    match store::save_setting(&state.pool, store::QILAN_SESSION_SETTING, &session).await {
        Ok(updated_at) => payload(
            StatusCode::OK,
            &json!({
                "configured": true,
                "updatedAt": updated_at.to_rfc3339(),
                "source": "settings",
            }),
            true,
        ),
        Err(err) => {
            tracing::error!(error = %err, "qilan setting write failed");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "设置保存失败，请稍后重试。",
                "SETTINGS_UNAVAILABLE",
                true,
            )
        }
    }
}

async fn clear_qilan_settings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    if !application_header(&headers) {
        return error_response(StatusCode::FORBIDDEN, "请求来源无效。", "", true);
    }
    match store::clear_setting(&state.pool, store::QILAN_SESSION_SETTING).await {
        Ok(_) => payload(
            StatusCode::OK,
            &json!({"configured": false, "updatedAt": null, "source": "server"}),
            true,
        ),
        Err(err) => {
            tracing::error!(error = %err, "qilan setting delete failed");
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                "设置清除失败，请稍后重试。",
                "SETTINGS_UNAVAILABLE",
                true,
            )
        }
    }
}

async fn node_link(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let parsed = match request_bytes(req).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let headers = parsed.headers;
    let form = parsed.form;
    if !authenticated(&state, &headers) {
        return unauthenticated();
    }
    if !application_header(&headers) {
        return error_response(StatusCode::FORBIDDEN, "请求来源无效。", "", true);
    }
    let identity = form.get("identity").cloned().unwrap_or_default();
    if identity.is_empty() || identity.len() > 512 {
        return error_response(StatusCode::BAD_REQUEST, "节点标识无效。", "", true);
    }
    match store::node_link(&state.pool, &identity).await {
        Err(err) => {
            tracing::warn!(error = %err, "node link lookup failed");
            read_failed()
        }
        Ok(None) => error_response(StatusCode::NOT_FOUND, "节点已失效，请刷新列表。", "", true),
        Ok(Some(link)) if link.trim().is_empty() => error_response(
            StatusCode::UNPROCESSABLE_ENTITY,
            "此节点暂无可用的节点链接。",
            "",
            true,
        ),
        Ok(Some(link)) => payload(
            StatusCode::OK,
            &json!({"format": "link", "content": link}),
            true,
        ),
    }
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

fn signed_request<'a>(
    method: &'a Method,
    uri: &'a Uri,
    headers: &'a HeaderMap,
    body: &'a [u8],
) -> SignedRequest<'a> {
    SignedRequest {
        method: method.as_str(),
        path: uri.path(),
        query: uri.query().unwrap_or(""),
        body,
        app_id: header_value(headers, "x-app-id"),
        timestamp: header_value(headers, "x-timestamp"),
        nonce: header_value(headers, "x-nonce"),
        signature: header_value(headers, "x-signature"),
        now: Utc::now().timestamp(),
    }
}

async fn open_countries(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let parsed = match request_bytes(req).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let signed = signed_request(&parsed.method, &parsed.uri, &parsed.headers, &parsed.body);
    let params = match state.cfg.open.authenticate(signed) {
        Ok(params) => params,
        Err(err) => return error_response(status_of(err.status), err.message, err.code, true),
    };
    match claim_nonce(&state, &parsed.headers).await {
        Ok(true) => {}
        Ok(false) => return replay_response(),
        Err(err) => {
            tracing::error!(error = %err, "open api nonce storage unavailable");
            return auth_unavailable();
        }
    }
    if !params.is_empty() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "国家列表接口不接受查询参数。",
            "INVALID_QUERY",
            false,
        );
    }
    match store::open_countries(&state.pool).await {
        Ok(data) => payload(StatusCode::OK, &json!({"code": "OK", "data": data}), false),
        Err(err) => {
            tracing::error!(error = %err, "open api country query failed");
            read_failed()
        }
    }
}

fn status_of(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn replay_response() -> Response {
    error_response(
        StatusCode::CONFLICT,
        "请求已使用，请生成新的 nonce 和签名。",
        "REPLAY_DETECTED",
        false,
    )
}

fn auth_unavailable() -> Response {
    error_response(
        StatusCode::SERVICE_UNAVAILABLE,
        "接口验签服务暂不可用。",
        "AUTH_UNAVAILABLE",
        false,
    )
}

async fn claim_nonce(state: &AppState, headers: &HeaderMap) -> Result<bool, String> {
    let app_id = headers
        .get("x-app-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let nonce = headers
        .get("x-nonce")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let now = Utc::now().timestamp();
    let claimed = store::claim_nonce(&state.pool, app_id, nonce, now).await?;
    if claimed {
        store::cleanup_nonces(&state.pool, now).await;
    }
    Ok(claimed)
}

pub async fn serve(config: ApiConfig) -> Result<(), String> {
    let pool = PgPool::connect(PgSettings::from_env()).await?;
    let state = Arc::new(AppState {
        pool,
        cfg: config.clone(),
        session: SessionSigner::new(),
        login: LoginLimiter::new(),
        last_heartbeat: Mutex::new(None),
        facts: Mutex::new(None),
    });
    store::ensure_schema(&state.pool).await?;
    let router = router(state);
    let addr = parse_listen(&config.listen)?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|err| format!("bind {addr}: {err}"))?;
    tracing::info!(%addr, "api listening");
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .map_err(|err| format!("serve: {err}"))
}

fn parse_listen(raw: &str) -> Result<SocketAddr, String> {
    let value = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .unwrap_or(raw);
    let value = value.trim_end_matches('/');
    let (host, port) = value
        .rsplit_once(':')
        .ok_or_else(|| format!("invalid API_LISTEN: {raw}"))?;
    let host = if host.is_empty() { "0.0.0.0" } else { host };
    let port: u16 = port
        .parse()
        .map_err(|_| format!("invalid API_LISTEN: {raw}"))?;
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    // Resolve hostnames once at startup.
    use std::net::ToSocketAddrs;
    (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("resolve {host}: {err}"))?
        .next()
        .ok_or_else(|| format!("resolve {host}: no address"))
}

fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/session", get(auth_session))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/services", get(services))
        .route(
            "/api/settings/qilan",
            get(qilan_settings)
                .post(update_qilan_settings)
                .delete(clear_qilan_settings),
        )
        .route("/api/results", get(results))
        .route("/api/nodes/link", post(node_link))
        .route("/api/open/v1/countries", get(open_countries))
        .route("/api/open/v1/nodes", get(open_nodes))
        .route("/api/downloads", any(download_unavailable))
        .route("/api/download", any(download_unavailable))
        .route("/", get(static_index))
        .route("/services", get(static_index))
        .route("/settings", get(static_index))
        .route("/login", get(static_index))
        // PHP's catch-all route also swallows method mismatches, so POST to a
        // GET-only endpoint is "接口不存在。" rather than axum's bare 405.
        .method_not_allowed_fallback(fallback)
        .fallback(fallback)
        .with_state(state)
}

async fn open_nodes(State(state): State<Arc<AppState>>, req: Request) -> Response {
    let parsed = match request_bytes(req).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let signed = signed_request(&parsed.method, &parsed.uri, &parsed.headers, &parsed.body);
    let params = match state.cfg.open.authenticate(signed) {
        Ok(params) => params,
        Err(err) => return error_response(status_of(err.status), err.message, err.code, true),
    };
    match claim_nonce(&state, &parsed.headers).await {
        Ok(true) => {}
        Ok(false) => return replay_response(),
        Err(err) => {
            tracing::error!(error = %err, "open api nonce storage unavailable");
            return auth_unavailable();
        }
    }
    let (country, page) = match validate_open_query(&params) {
        Ok(value) => value,
        Err(response) => return response,
    };
    match store::open_nodes(&state.pool, &country, page, state.cfg.limits.voting_version).await {
        Ok(data) => payload(StatusCode::OK, &json!({"code": "OK", "data": data}), false),
        Err(err) => {
            tracing::error!(error = %err, "open api node query failed");
            read_failed()
        }
    }
}

fn validate_open_query(params: &HashMap<String, String>) -> Result<(String, i64), Response> {
    if params
        .keys()
        .any(|key| !matches!(key.as_str(), "country" | "mode" | "page"))
    {
        return Err(open_query_invalid());
    }
    let country = params
        .get("country")
        .map(|value| value.to_uppercase())
        .unwrap_or_default();
    if country.len() != 2 || !country.chars().all(|c| c.is_ascii_uppercase()) || country == "ZZ" {
        return Err(open_query_invalid());
    }
    if params.get("mode").map(String::as_str).unwrap_or("standard") != "standard" {
        return Err(error_response(
            StatusCode::BAD_REQUEST,
            "仅支持 standard 模式。",
            "INVALID_MODE",
            false,
        ));
    }
    let page = params.get("page").map(String::as_str).unwrap_or("1");
    if page.is_empty()
        || !page.chars().all(|c| c.is_ascii_digit())
        || page.starts_with('0')
        || page.len() > 10
        || page.parse::<i64>().map(|v| v > 2147483647).unwrap_or(true)
    {
        return Err(open_query_invalid());
    }
    Ok((country, page.parse().unwrap_or(1)))
}

fn open_query_invalid() -> Response {
    error_response(
        StatusCode::BAD_REQUEST,
        "请提供有效的 country 和正整数 page，每页固定 10 条。",
        "INVALID_QUERY",
        false,
    )
}

async fn download_unavailable() -> Response {
    error_response(StatusCode::NOT_FOUND, "订阅下载暂不可用。", "", false)
}

fn static_response(body: Vec<u8>, content_type: &str, cache: Option<&str>) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type);
    if let Some(cache) = cache {
        builder = builder.header(header::CACHE_CONTROL, cache);
    }
    builder
        .body(Body::from(body))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn index_response(dir: &PathBuf) -> Response {
    match tokio::fs::read(dir.join("index.html")).await {
        Ok(body) => static_response(body, "text/html; charset=utf-8", Some("no-cache")),
        Err(_) => plain_404(),
    }
}

fn plain_404() -> Response {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header("x-content-type-options", "nosniff")
        .body(Body::from("404 page not found\n"))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

async fn static_index(State(state): State<Arc<AppState>>) -> Response {
    index_response(&state.cfg.static_dir).await
}

fn content_type_for(path: &str) -> &'static str {
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
    {
        Some(ext) if ext == "html" => "text/html; charset=utf-8",
        Some(ext) if ext == "js" || ext == "mjs" => "text/javascript; charset=utf-8",
        Some(ext) if ext == "css" => "text/css; charset=utf-8",
        Some(ext) if ext == "json" => "application/json; charset=utf-8",
        Some(ext) if ext == "svg" => "image/svg+xml",
        Some(ext) if ext == "png" => "image/png",
        Some(ext) if ext == "jpg" || ext == "jpeg" => "image/jpeg",
        Some(ext) if ext == "webp" => "image/webp",
        Some(ext) if ext == "ico" => "image/x-icon",
        Some(ext) if ext == "woff2" => "font/woff2",
        Some(ext) if ext == "woff" => "font/woff",
        Some(ext) if ext == "txt" => "text/plain; charset=utf-8",
        Some(ext) if ext == "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn fallback(State(state): State<Arc<AppState>>, method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        return error_response(
            StatusCode::NOT_FOUND,
            "接口不存在。",
            "",
            path.starts_with("/api/open/"),
        );
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return plain_404();
    }
    if matches!(path, "/" | "/services" | "/settings" | "/login") {
        return index_response(&state.cfg.static_dir).await;
    }
    let relative = path.trim_start_matches('/');
    if relative.is_empty()
        || relative
            .split('/')
            .any(|segment| segment == ".." || segment.contains('\\'))
    {
        return plain_404();
    }
    let file = state.cfg.static_dir.join(relative);
    match tokio::fs::metadata(&file).await {
        Ok(meta) if meta.is_file() => match tokio::fs::read(&file).await {
            Ok(body) => static_response(body, content_type_for(path), None),
            Err(_) => plain_404(),
        },
        _ => plain_404(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_listen_variants() {
        assert_eq!(
            parse_listen("http://127.0.0.1:3001").unwrap().to_string(),
            "127.0.0.1:3001"
        );
        assert_eq!(
            parse_listen("0.0.0.0:8080").unwrap().to_string(),
            "0.0.0.0:8080"
        );
        assert!(parse_listen("nonsense").is_err());
    }

    #[test]
    fn first_query_value_wins() {
        let form = parse_form("q=a+b&q=second&empty=&flag");
        assert_eq!(form["q"], "a b");
        assert_eq!(form["empty"], "");
        assert_eq!(form["flag"], "");
    }

    #[test]
    fn bcrypt_hash_detection() {
        assert!(is_bcrypt_hash(&format!("$2y$10${}", "a".repeat(53))));
        assert!(!is_bcrypt_hash("plain"));
    }

    #[test]
    fn parses_json_login_bodies() {
        let form = json_form(br#"{"username":"probe","password":"probe-secret"}"#);
        assert_eq!(form["username"], "probe");
        assert_eq!(form["password"], "probe-secret");
        assert!(json_form(b"not json").is_empty());
    }

    #[test]
    fn verifies_php_bcrypt_hashes() {
        // Generated by PHP 8.5 `password_hash('probe-secret', PASSWORD_BCRYPT)`.
        let hash = "$2y$12$DHXGgctyGdEI9IUc/Cdp7uggTPGfuhA2MNOwnjcjRq4C6g2RtqYCm";
        assert!(password_matches("probe-secret", hash));
        assert!(!password_matches("wrong", hash));
    }

    #[test]
    fn normalizes_pasted_qilan_cookies() {
        assert_eq!(normalize_qilan_session("  abc123  ").unwrap(), "abc123");
        assert_eq!(normalize_qilan_session("session=abc123").unwrap(), "abc123");
        assert_eq!(
            normalize_qilan_session("Cookie: foo=bar; session=\"abc123\"").unwrap(),
            "abc123"
        );
        assert!(normalize_qilan_session("").is_err());
        assert!(normalize_qilan_session("foo=bar").is_err());
        assert!(normalize_qilan_session("abc 123").is_err());
        assert!(normalize_qilan_session("中文").is_err());
    }
}
