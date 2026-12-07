//! Gateway: one port serving the WebSocket control plane (protocol v4 frames:
//! `req`/`res`/`event`, `connect.challenge` → `connect` → `hello-ok`), the chat window
//! (`/`, `/app.js`, `/app.css`) and HTTP endpoints (`/health`, optional OpenAI-compatible
//! `/v1/chat/completions`).

use crate::agent::{Agent, AgentEvent};
use crate::approval::{ApprovalRequest, Approver};
use crate::config::{AuthMode, Config};
use anyhow::{Context, Result, bail};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{Message as WsMessage, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event as SseEvent, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Notify, OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

pub const PROTOCOL_VERSION: u64 = 4;
const MAX_PREAUTH_PAYLOAD: usize = 64 * 1024;
/// Largest WebSocket frame, also before authentication (a chat message is far smaller).
const MAX_PAYLOAD: usize = 1024 * 1024;
/// Open WebSocket connections at the same time.
const MAX_CONNECTIONS: usize = 64;
/// Requests of one connection running at the same time; more wait (the reader stops reading).
const MAX_IN_FLIGHT: usize = 8;
/// Frames queued for a client that does not read; past this the connection is closed.
const MAX_QUEUED_FRAMES: usize = 1024;
const MAX_IDEMPOTENCY_KEY: usize = 128;
/// How long a pending approval waits for the person before it counts as declined.
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Errors sent to clients are cut to this many characters; the full chain goes to the log.
const MAX_CLIENT_ERROR: usize = 300;
const TICK_INTERVAL: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const OPERATOR_SCOPES: &[&str] = &["operator.admin", "operator.read", "operator.write"];
const METHODS: &[&str] = &[
    "health",
    "status",
    "models.list",
    "sessions.list",
    "sessions.reset",
    "chat.history",
    "chat.send",
    "approval.resolve",
    "kiosk.list",
    "kiosk.set",
    "kiosk.publish",
];
const EVENTS: &[&str] = &[
    "connect.challenge",
    "tick",
    "chat",
    "agent",
    "approval.request",
];

pub struct GatewayState {
    pub agent: Arc<Agent>,
    pub auth_mode: AuthMode,
    pub token: Option<String>,
    pub chat_completions: bool,
    /// Idempotency keys of accepted `chat.send` requests, bounded.
    seen_sends: Mutex<(HashSet<String>, std::collections::VecDeque<String>)>,
    next_conn: AtomicU64,
    connections: Arc<Semaphore>,
}

impl GatewayState {
    pub fn new(agent: Arc<Agent>, config: &Config, token: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            agent,
            auth_mode: config.gateway.auth.mode,
            token,
            chat_completions: config.gateway.http.chat_completions,
            seen_sends: Mutex::new(Default::default()),
            next_conn: AtomicU64::new(1),
            connections: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
        })
    }

    fn token_matches(&self, presented: Option<&str>) -> bool {
        match self.auth_mode {
            AuthMode::None => true,
            AuthMode::Token => match (&self.token, presented) {
                (Some(expected), Some(given)) => {
                    expected.len() == given.len()
                        && bool::from(expected.as_bytes().ct_eq(given.as_bytes()))
                }
                _ => false,
            },
        }
    }

    /// Record an idempotency key; false when it was already accepted.
    async fn accept_send(&self, key: &str) -> bool {
        let mut guard = self.seen_sends.lock().await;
        let (set, order) = &mut *guard;
        if !set.insert(key.to_string()) {
            return false;
        }
        order.push_back(key.to_string());
        if order.len() > 4096
            && let Some(old) = order.pop_front()
        {
            set.remove(&old);
        }
        true
    }
}

pub fn router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/", get(root))
        .route("/app.js", get(ui_js))
        .route("/app.css", get(ui_css))
        .route("/health", get(health))
        .route("/apps/{id}", get(user_app_redirect))
        .route("/apps/{id}/", get(user_app_index))
        .route("/apps/{id}/{*path}", get(user_app_file))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(state)
}

/// Refuse unsafe exposure: a non-loopback bind always requires token auth, and is plain text,
/// so it also needs `gateway.allowPlaintextLan` (the ISO keeps 127.0.0.1 behind nginx TLS).
pub fn check_bind(bind: &str, mode: AuthMode, allow_plaintext_lan: bool) -> Result<IpAddr> {
    let ip: IpAddr = bind
        .parse()
        .with_context(|| format!("gateway.bind `{bind}` is not an IP address"))?;
    if !ip.is_loopback() && mode == AuthMode::None {
        bail!(
            "refusing to bind {bind} with gateway.auth.mode = \"none\"; use token auth or bind 127.0.0.1"
        );
    }
    if !ip.is_loopback() && !allow_plaintext_lan {
        bail!(
            "refusing to bind {bind}: the Gateway speaks plain HTTP and the token would cross the network \
             unencrypted; keep 127.0.0.1 behind a TLS front (nginx) or set gateway.allowPlaintextLan"
        );
    }
    Ok(ip)
}

/// Host part of a `Host` header or an origin URL, lowercased, without port or brackets.
fn host_only(value: &str) -> String {
    let value = value
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(value);
    let value = value.split('/').next().unwrap_or(value);
    let host = if let Some(rest) = value.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        value.rsplit_once(':').map(|(h, _)| h).unwrap_or(value)
    };
    host.to_ascii_lowercase()
}

/// A browser page may open the WebSocket only from the Gateway's own origin: another site the user
/// visits (or a DNS-rebinding page) is refused before any frame. Clients without `Origin` (CLI,
/// apps) are not browsers and authenticate with the token as before.
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let origin = host_only(origin);
    !origin.is_empty() && origin == host_only(host)
}

fn client_error(error: &anyhow::Error) -> String {
    let full = format!("{error:#}");
    tracing::warn!("request failed: {full}");
    full.chars().take(MAX_CLIENT_ERROR).collect()
}

pub async fn serve(state: Arc<GatewayState>, addr: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("cannot listen on {addr} (is another gateway running?)"))?;
    tracing::info!("gateway listening on ws://{addr} (protocol v{PROTOCOL_VERSION})");
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("gateway server failed")
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
    tracing::info!("gateway shutting down");
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn root(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Ok(upgrade) = upgrade else {
        return ui_asset(UI_HTML, "text/html; charset=utf-8");
    };
    if !origin_allowed(&headers) {
        return (StatusCode::FORBIDDEN, "origin not allowed\n").into_response();
    }
    let Ok(permit) = state.connections.clone().try_acquire_owned() else {
        return (StatusCode::SERVICE_UNAVAILABLE, "too many connections\n").into_response();
    };
    upgrade
        .max_message_size(MAX_PAYLOAD)
        .max_frame_size(MAX_PAYLOAD)
        .on_upgrade(move |socket| connection(state, socket, permit))
}

// ---------- Chat window ----------

const UI_HTML: &str = include_str!("ui/index.html");
const UI_JS: &str = include_str!("ui/app.js");
const UI_CSS: &str = include_str!("ui/app.css");

/// Static chat window assets: same-origin only, no inline code, not cached, not framed.
fn ui_asset(body: &'static str, content_type: &'static str) -> Response {
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             img-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn ui_js() -> Response {
    ui_asset(UI_JS, "text/javascript; charset=utf-8")
}

async fn ui_css() -> Response {
    ui_asset(UI_CSS, "text/css; charset=utf-8")
}

// ---------- User apps (see crate::kiosk) ----------

async fn user_app_redirect(Path(id): Path<String>) -> Response {
    if !crate::kiosk::valid_name(&id) {
        return StatusCode::NOT_FOUND.into_response();
    }
    axum::response::Redirect::permanent(&format!("/apps/{id}/")).into_response()
}

async fn user_app_index(
    State(state): State<Arc<GatewayState>>,
    Path(id): Path<String>,
) -> Response {
    serve_user_app(&state, &id, "").await
}

async fn user_app_file(
    State(state): State<Arc<GatewayState>>,
    Path((id, path)): Path<(String, String)>,
) -> Response {
    serve_user_app(&state, &id, &path).await
}

/// A published user app's file, as a sandboxed document with an opaque origin.
async fn serve_user_app(state: &GatewayState, id: &str, path: &str) -> Response {
    let workspace = state.agent.tool_context().workspace.clone();
    let Some(file) = crate::kiosk::published_file(&workspace, id, path) else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let Ok(body) = tokio::fs::read(&file).await else {
        return (StatusCode::NOT_FOUND, "not found\n").into_response();
    };
    let mut response = body.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(crate::kiosk::content_type(&file)),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(crate::kiosk::USER_APP_CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION"), "protocol": PROTOCOL_VERSION }))
}

fn error_body(code: &str, message: impl Into<String>) -> Value {
    json!({ "code": code, "message": message.into() })
}

fn response(id: &Value, result: Result<Value, Value>) -> Value {
    match result {
        Ok(payload) => json!({ "type": "res", "id": id, "ok": true, "payload": payload }),
        Err(error) => json!({ "type": "res", "id": id, "ok": false, "error": error }),
    }
}

struct Outbound {
    tx: mpsc::Sender<Value>,
    seq: AtomicU64,
    /// Signalled when the client stopped reading and its queue is full: the connection closes.
    overflow: Notify,
    /// Approvals this connection was asked for and has not answered yet.
    approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
}

impl Outbound {
    fn event(&self, name: &str, payload: Value) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        self.send(json!({ "type": "event", "event": name, "payload": payload, "seq": seq }));
    }
    fn send(&self, frame: Value) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.tx.try_send(frame) {
            self.overflow.notify_one();
        }
    }
}

/// Approver for runs started on this connection: an `approval.request` event, then the answer the
/// client sends with `approval.resolve`. No answer in time, or the connection closing, is a no.
fn connection_approver(out: Arc<Outbound>, run_id: String, session_key: String) -> Approver {
    Arc::new(move |request: ApprovalRequest| {
        let out = out.clone();
        let run_id = run_id.clone();
        let session_key = session_key.clone();
        Box::pin(async move {
            let id = uuid::Uuid::new_v4().to_string();
            let (tx, rx) = oneshot::channel();
            out.approvals.lock().await.insert(id.clone(), tx);
            out.event(
                "approval.request",
                json!({ "id": id, "runId": run_id, "sessionKey": session_key,
                        "tool": request.tool, "input": request.input, "summary": request.summary }),
            );
            let answer = tokio::time::timeout(APPROVAL_TIMEOUT, rx).await;
            out.approvals.lock().await.remove(&id);
            matches!(answer, Ok(Ok(true)))
        })
    })
}

async fn connection(state: Arc<GatewayState>, socket: WebSocket, _permit: OwnedSemaphorePermit) {
    let conn_id = format!("conn-{}", state.next_conn.fetch_add(1, Ordering::Relaxed));
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::channel::<Value>(MAX_QUEUED_FRAMES);
    let writer = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if sink
                .send(WsMessage::Text(frame.to_string().into()))
                .await
                .is_err()
            {
                break;
            }
        }
        let _ = sink.close().await;
    });
    let out = Arc::new(Outbound {
        tx,
        seq: AtomicU64::new(0),
        overflow: Notify::new(),
        approvals: Mutex::new(HashMap::new()),
    });

    let nonce = uuid::Uuid::new_v4().to_string();
    out.event(
        "connect.challenge",
        json!({ "nonce": nonce, "ts": now_ms() }),
    );

    // Handshake: the first frame must be a valid `connect` request.
    let first = tokio::time::timeout(CONNECT_TIMEOUT, stream.next()).await;
    let Ok(Some(Ok(WsMessage::Text(text)))) = first else {
        drop(out);
        let _ = writer.await;
        return;
    };
    if text.len() > MAX_PREAUTH_PAYLOAD {
        drop(out);
        let _ = writer.await;
        return;
    }
    let frame: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let id = frame.get("id").cloned().unwrap_or(Value::Null);
    if frame["type"] != "req" || frame["method"] != "connect" {
        out.send(response(
            &id,
            Err(error_body(
                "INVALID_REQUEST",
                "first frame must be a connect request",
            )),
        ));
        drop(out);
        let _ = writer.await;
        return;
    }
    let params = &frame["params"];
    let min = params["minProtocol"].as_u64().unwrap_or(0);
    let max = params["maxProtocol"].as_u64().unwrap_or(0);
    if !(min..=max).contains(&PROTOCOL_VERSION) {
        out.send(response(
            &id,
            Err(error_body(
                "INVALID_REQUEST",
                format!("protocol {PROTOCOL_VERSION} is outside {min}..={max}"),
            )),
        ));
        drop(out);
        let _ = writer.await;
        return;
    }
    let presented = params["auth"]["token"]
        .as_str()
        .or_else(|| params["auth"]["password"].as_str());
    if !state.token_matches(presented) {
        out.send(response(
            &id,
            Err(json!({
                "code": "FORBIDDEN",
                "message": "gateway token missing or wrong; run `openclaw gateway token` on the gateway host",
                "details": { "code": "AUTH_TOKEN_MISMATCH", "retryable": false, "pauseReconnect": true }
            })),
        ));
        drop(out);
        let _ = writer.await;
        return;
    }
    let role = params["role"].as_str().unwrap_or("operator");
    if role != "operator" {
        out.send(response(
            &id,
            Err(error_body(
                "FORBIDDEN",
                format!("role `{role}` is not supported by this gateway"),
            )),
        ));
        drop(out);
        let _ = writer.await;
        return;
    }
    let requested: Vec<String> = params["scopes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let scopes: Vec<&str> = if requested.is_empty() {
        OPERATOR_SCOPES.to_vec()
    } else {
        OPERATOR_SCOPES
            .iter()
            .copied()
            .filter(|s| requested.iter().any(|r| r == s))
            .collect()
    };
    let scopes: Arc<Vec<String>> = Arc::new(scopes.iter().map(|s| s.to_string()).collect());
    out.send(response(
        &id,
        Ok(json!({
            "type": "hello-ok",
            "protocol": PROTOCOL_VERSION,
            "server": { "version": env!("CARGO_PKG_VERSION"), "connId": conn_id },
            "features": { "methods": METHODS, "events": EVENTS },
            "snapshot": { "model": state.agent.model_ref() },
            "auth": { "role": "operator", "scopes": *scopes },
            "policy": {
                "maxPayload": MAX_PAYLOAD,
                "maxBufferedBytes": 2 * MAX_PAYLOAD,
                "tickIntervalMs": TICK_INTERVAL.as_millis() as u64
            }
        })),
    ));

    let ticker_out = out.clone();
    let ticker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK_INTERVAL);
        interval.tick().await;
        loop {
            interval.tick().await;
            ticker_out.event("tick", json!({ "ts": now_ms() }));
        }
    });

    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT));
    loop {
        let message = tokio::select! {
            message = stream.next() => message,
            _ = out.overflow.notified() => break,
        };
        let Some(Ok(message)) = message else { break };
        let text = match message {
            WsMessage::Text(text) => text,
            WsMessage::Close(_) => break,
            _ => continue,
        };
        let frame: Value = match serde_json::from_str(&text) {
            Ok(frame) => frame,
            Err(_) => {
                out.send(response(
                    &Value::Null,
                    Err(error_body("INVALID_REQUEST", "frame is not JSON")),
                ));
                continue;
            }
        };
        let id = frame.get("id").cloned().unwrap_or(Value::Null);
        if frame["type"] != "req" || !frame["method"].is_string() {
            out.send(response(
                &id,
                Err(error_body(
                    "INVALID_REQUEST",
                    "expected {type:\"req\", id, method, params}",
                )),
            ));
            continue;
        }
        let state = state.clone();
        let out = out.clone();
        let scopes = scopes.clone();
        let Ok(permit) = in_flight.clone().acquire_owned().await else {
            break;
        };
        // Requests complete concurrently; responses may arrive out of order.
        tokio::spawn(async move {
            let _permit = permit;
            let method = frame["method"].as_str().unwrap_or_default().to_string();
            let result = dispatch(&state, &out, &scopes, &method, &frame["params"]).await;
            out.send(response(&id, result));
        });
    }
    ticker.abort();
    // Pending approvals of this connection count as declined (their senders are dropped).
    out.approvals.lock().await.clear();
    drop(out);
    let _ = writer.await;
}

fn require_scope(scopes: &[String], scope: &str) -> Result<(), Value> {
    if scopes.iter().any(|s| s == scope || s == "operator.admin") {
        Ok(())
    } else {
        Err(error_body("FORBIDDEN", format!("missing scope {scope}")))
    }
}

fn param_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, Value> {
    params
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error_body("INVALID_REQUEST", format!("params.{key} is required")))
}

async fn dispatch(
    state: &Arc<GatewayState>,
    out: &Arc<Outbound>,
    scopes: &[String],
    method: &str,
    params: &Value,
) -> Result<Value, Value> {
    let internal = |error: anyhow::Error| error_body("UNAVAILABLE", client_error(&error));
    match method {
        "health" => Ok(json!({ "ok": true, "ts": now_ms() })),
        "status" => {
            require_scope(scopes, "operator.read")?;
            Ok(json!({ "version": env!("CARGO_PKG_VERSION"), "model": state.agent.model_ref() }))
        }
        "models.list" => {
            require_scope(scopes, "operator.read")?;
            Ok(
                json!({ "models": state.agent.model_refs().iter().enumerate()
                .map(|(i, id)| json!({ "id": id, "default": i == 0, "fallback": i > 0 }))
                .collect::<Vec<_>>() }),
            )
        }
        "sessions.list" => {
            require_scope(scopes, "operator.read")?;
            let sessions = state.agent.store().list().await.map_err(internal)?;
            Ok(json!({ "sessions": sessions }))
        }
        "sessions.reset" => {
            require_scope(scopes, "operator.write")?;
            let key = param_str(params, "sessionKey")?;
            let existed = state.agent.store().reset(key).await.map_err(internal)?;
            Ok(json!({ "ok": true, "existed": existed }))
        }
        "chat.history" => {
            require_scope(scopes, "operator.read")?;
            let key = param_str(params, "sessionKey")?;
            let messages = state.agent.store().history(key).await.map_err(internal)?;
            Ok(json!({ "sessionKey": key, "messages": messages }))
        }
        "chat.send" => {
            require_scope(scopes, "operator.write")?;
            let key = param_str(params, "sessionKey")?.to_string();
            crate::store::validate_session_key(&key)
                .map_err(|e| error_body("INVALID_REQUEST", e.to_string()))?;
            let text = params
                .get("message")
                .and_then(Value::as_str)
                .ok_or_else(|| error_body("INVALID_REQUEST", "params.message is required"))?
                .to_string();
            let idempotency = param_str(params, "idempotencyKey")?.to_string();
            if idempotency.len() > MAX_IDEMPOTENCY_KEY {
                return Err(error_body(
                    "INVALID_REQUEST",
                    format!("params.idempotencyKey is longer than {MAX_IDEMPOTENCY_KEY}"),
                ));
            }
            if !state.accept_send(&idempotency).await {
                return Ok(json!({ "runId": idempotency, "status": "duplicate" }));
            }
            let run_id = idempotency;
            spawn_chat_run(state.clone(), out.clone(), run_id.clone(), key, text);
            Ok(json!({ "runId": run_id, "status": "started" }))
        }
        "kiosk.list" => {
            require_scope(scopes, "operator.read")?;
            let tools = state.agent.tool_context();
            let (system, system_error) = match crate::kiosk::system_apps(&tools.apps).await {
                Ok(list) => (list.map(Value::from).unwrap_or(Value::Null), Value::Null),
                Err(error) => (Value::Null, Value::from(client_error(&error))),
            };
            Ok(json!({
                "system": system,
                "systemError": system_error,
                "mine": crate::kiosk::user_apps(&tools.workspace),
            }))
        }
        "kiosk.set" => {
            require_scope(scopes, "operator.write")?;
            let app = param_str(params, "app")?;
            let enabled = params
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| error_body("INVALID_REQUEST", "params.enabled must be a boolean"))?;
            let output =
                crate::kiosk::set_system_app(&state.agent.tool_context().apps, app, enabled)
                    .await
                    .map_err(internal)?;
            Ok(json!({ "ok": true, "output": output }))
        }
        "kiosk.publish" => {
            require_scope(scopes, "operator.write")?;
            let app = param_str(params, "app")?;
            let published = params
                .get("published")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    error_body("INVALID_REQUEST", "params.published must be a boolean")
                })?;
            crate::kiosk::set_published(&state.agent.tool_context().workspace, app, published)
                .map_err(|e| error_body("INVALID_REQUEST", client_error(&e)))?;
            Ok(json!({ "ok": true, "published": published }))
        }
        "approval.resolve" => {
            require_scope(scopes, "operator.write")?;
            let id = param_str(params, "id")?;
            let approve = params
                .get("approve")
                .and_then(Value::as_bool)
                .ok_or_else(|| error_body("INVALID_REQUEST", "params.approve must be a boolean"))?;
            match out.approvals.lock().await.remove(id) {
                Some(tx) => {
                    let _ = tx.send(approve);
                    Ok(json!({ "ok": true }))
                }
                None => Err(error_body(
                    "NOT_FOUND",
                    "no pending approval with that id on this connection (expired or answered)",
                )),
            }
        }
        other => Err(error_body(
            "INVALID_REQUEST",
            format!("unknown method `{other}`"),
        )),
    }
}

fn spawn_chat_run(
    state: Arc<GatewayState>,
    out: Arc<Outbound>,
    run_id: String,
    key: String,
    text: String,
) {
    tokio::spawn(async move {
        let approver = connection_approver(out.clone(), run_id.clone(), key.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let forward_out = out.clone();
        let forward_run = run_id.clone();
        let forward_key = key.clone();
        let forwarder = tokio::spawn(async move {
            let mut seq = 0u64;
            while let Some(event) = rx.recv().await {
                let (phase, data) = match &event {
                    AgentEvent::ToolStart { name, input } => {
                        let preview: String = input.to_string().chars().take(200).collect();
                        ("start", json!({ "name": name, "input": preview }))
                    }
                    AgentEvent::ToolEnd { name, ok } => ("end", json!({ "name": name, "ok": ok })),
                };
                forward_out.event(
                    "agent",
                    json!({ "runId": forward_run, "sessionKey": forward_key, "seq": seq,
                            "stream": "tool", "phase": phase, "data": data }),
                );
                seq += 1;
            }
            seq
        });
        let result = state
            .agent
            .run_turn(&key, &text, Some(tx), Some(approver))
            .await;
        let seq = forwarder.await.unwrap_or(0);
        match result {
            Ok(outcome) => out.event(
                "chat",
                json!({
                    "runId": run_id, "sessionKey": key, "seq": seq, "state": "final",
                    "message": { "role": "assistant", "content": [{ "type": "text", "text": outcome.text }] },
                    "usage": outcome.usage, "stopReason": outcome.stop_reason
                }),
            ),
            Err(error) => {
                let message = client_error(&error);
                out.event(
                    "chat",
                    json!({ "runId": run_id, "sessionKey": key, "seq": seq, "state": "error", "errorMessage": message }),
                )
            }
        }
    });
}

// ---------- OpenAI-compatible HTTP ----------

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
}

fn http_error(status: StatusCode, kind: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({ "error": { "message": message.into(), "type": kind } })),
    )
        .into_response()
}

fn http_guard(state: &GatewayState, headers: &HeaderMap) -> Option<Response> {
    if !state.chat_completions {
        return Some(http_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "enable gateway.http.chatCompletions to use this endpoint",
        ));
    }
    if !state.token_matches(bearer(headers)) {
        return Some(http_error(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing or wrong bearer token",
        ));
    }
    None
}

async fn models(State(state): State<Arc<GatewayState>>, headers: HeaderMap) -> Response {
    if let Some(denied) = http_guard(&state, &headers) {
        return denied;
    }
    Json(json!({ "object": "list", "data": [{ "id": "openclaw", "object": "model", "owned_by": "openclaw" }] }))
        .into_response()
}

async fn chat_completions(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if let Some(denied) = http_guard(&state, &headers) {
        return denied;
    }
    let Some(text) = body["messages"].as_array().and_then(|messages| {
        messages
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .map(|m| match &m["content"] {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(""),
                _ => String::new(),
            })
    }) else {
        return http_error(
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "messages must contain a user message",
        );
    };
    // A stable session comes from the header or the OpenAI `user` field; otherwise each request is fresh.
    let session = headers
        .get("x-openclaw-session-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| body["user"].as_str().map(|u| format!("http:{u}")))
        .unwrap_or_else(|| format!("http:{}", uuid::Uuid::new_v4()));
    let outcome = match state.agent.run_turn(&session, &text, None, None).await {
        Ok(outcome) => outcome,
        Err(error) => {
            return http_error(StatusCode::BAD_GATEWAY, "api_error", client_error(&error));
        }
    };
    let id = format!("chatcmpl-{}", uuid::Uuid::new_v4().simple());
    let created = now_ms() / 1000;
    if body["stream"].as_bool() == Some(true) {
        let chunk = json!({
            "id": id, "object": "chat.completion.chunk", "created": created, "model": "openclaw",
            "choices": [{ "index": 0, "delta": { "role": "assistant", "content": outcome.text }, "finish_reason": "stop" }]
        });
        let events = vec![
            Ok::<_, std::convert::Infallible>(SseEvent::default().data(chunk.to_string())),
            Ok(SseEvent::default().data("[DONE]")),
        ];
        return Sse::new(futures_util::stream::iter(events)).into_response();
    }
    Json(json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": "openclaw",
        "choices": [{ "index": 0, "message": { "role": "assistant", "content": outcome.text }, "finish_reason": "stop" }],
        "usage": {
            "prompt_tokens": outcome.usage.input_tokens,
            "completion_tokens": outcome.usage.output_tokens,
            "total_tokens": outcome.usage.input_tokens + outcome.usage.output_tokens
        }
    }))
    .into_response()
}
