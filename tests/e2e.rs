//! End-to-end: a local fake model server drives real tool calls through the agent,
//! the Gateway WebSocket protocol, and the OpenAI-compatible HTTP endpoint.

use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use openclaw::agent::Agent;
use openclaw::config::{AuthMode, Config, Paths, ProviderConfig, ProviderKind};
use openclaw::gateway::{self, GatewayState};
use openclaw::store::Store;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// Fake model: first call asks to write a file, second call answers with text.
async fn fake_anthropic(Json(body): Json<Value>) -> Json<Value> {
    let last = body["messages"].as_array().unwrap().last().unwrap().clone();
    let has_tool_result = last["content"]
        .as_array()
        .map(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
        .unwrap_or(false);
    if has_tool_result {
        Json(json!({
            "content": [{ "type": "text", "text": "done: file written" }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 20, "output_tokens": 5 }
        }))
    } else {
        Json(json!({
            "content": [
                { "type": "text", "text": "writing" },
                { "type": "tool_use", "id": "t1", "name": "write", "input": { "path": "out.txt", "content": "hola" } }
            ],
            "stop_reason": "tool_use",
            "usage": { "input_tokens": 10, "output_tokens": 5 }
        }))
    }
}

async fn fake_openai(Json(body): Json<Value>) -> Json<Value> {
    let last = body["messages"].as_array().unwrap().last().unwrap().clone();
    if last["role"] == "tool" {
        let echoed = last["content"].as_str().unwrap_or_default().to_string();
        Json(json!({
            "choices": [{ "message": { "role": "assistant", "content": format!("listed: {}", echoed.trim()) }, "finish_reason": "stop" }],
            "usage": { "prompt_tokens": 7, "completion_tokens": 3 }
        }))
    } else {
        Json(json!({
            "choices": [{ "message": { "role": "assistant", "content": null, "tool_calls": [
                { "id": "c1", "type": "function", "function": { "name": "exec", "arguments": "{\"command\":\"echo from-exec\"}" } }
            ] }, "finish_reason": "tool_calls" }],
            "usage": { "prompt_tokens": 5, "completion_tokens": 2 }
        }))
    }
}

async fn spawn(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

async fn setup(kind: ProviderKind) -> (tempfile::TempDir, Arc<Agent>, Config) {
    setup_with(kind, |_| {}).await
}

async fn setup_with(
    kind: ProviderKind,
    adjust: impl FnOnce(&mut Config),
) -> (tempfile::TempDir, Arc<Agent>, Config) {
    let model_addr = spawn(
        Router::new()
            .route("/v1/messages", post(fake_anthropic))
            .route("/v1/chat/completions", post(fake_openai)),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::from_state_dir(dir.path().to_path_buf());
    paths.ensure_state_dir().unwrap();
    let mut config = Config::default();
    let base = match kind {
        ProviderKind::Anthropic => format!("http://{model_addr}"),
        ProviderKind::Openai => format!("http://{model_addr}/v1"),
    };
    config.providers.insert(
        "fake".into(),
        ProviderConfig {
            kind,
            base_url: Some(base),
            api_key_env: Some("OPENCLAW_TEST_FAKE_KEY".into()),
        },
    );
    // SAFETY: tests only set this fixed test-only variable to the same value.
    unsafe { std::env::set_var("OPENCLAW_TEST_FAKE_KEY", "test-key") };
    config.agent.model = "fake/model-1".into();
    config.gateway.http.chat_completions = true;
    // The test binary is not `openclaw`, so it cannot be the exec sandbox launcher (tests/sandbox.rs
    // covers the sandbox with the real binary); these tests also run tools without a person to ask.
    config.tools.sandbox_exec = false;
    config.tools.auto_approve = true;
    adjust(&mut config);
    let store = Store::open(&paths.database).unwrap();
    let agent = Arc::new(Agent::new(config.clone(), &paths, store, None).unwrap());
    (dir, agent, config)
}

#[tokio::test]
async fn anthropic_tool_loop_writes_file_and_persists_transcript() {
    let (dir, agent, _) = setup(ProviderKind::Anthropic).await;
    let outcome = agent
        .run_turn("main", "write hola to out.txt", None, None)
        .await
        .unwrap();
    assert_eq!(outcome.text, "done: file written");
    assert_eq!(outcome.tool_calls, 1);
    assert_eq!(outcome.usage.input_tokens, 30);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("workspace/out.txt")).unwrap(),
        "hola"
    );
    // user, assistant(tool_use), user(tool_result), assistant(final)
    assert_eq!(agent.store().history("main").await.unwrap().len(), 4);
}

#[tokio::test]
async fn openai_tool_loop_runs_exec() {
    let (_dir, agent, _) = setup(ProviderKind::Openai).await;
    let outcome = agent.run_turn("s1", "run echo", None, None).await.unwrap();
    assert!(outcome.text.contains("from-exec"), "{}", outcome.text);
    assert!(outcome.text.contains("exit code: 0"));
}

#[tokio::test]
async fn gateway_ws_handshake_auth_and_chat_send() {
    let (_dir, agent, config) = setup(ProviderKind::Anthropic).await;
    let state = GatewayState::new(agent, &config, Some("secret-token".into()));
    let addr = spawn(gateway::router(state)).await;

    // Wrong token is refused with FORBIDDEN.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
        .await
        .unwrap();
    let challenge: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(challenge["event"], "connect.challenge");
    ws.send(WsMessage::text(json!({"type":"req","id":"1","method":"connect","params":{
        "minProtocol":4,"maxProtocol":4,"client":{"id":"test"},"role":"operator","auth":{"token":"nope"}}}).to_string()))
        .await
        .unwrap();
    let denied: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(denied["ok"], false);
    assert_eq!(denied["error"]["code"], "FORBIDDEN");

    // Right token: hello-ok, then chat.send streams a final chat event.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
        .await
        .unwrap();
    let _challenge = ws.next().await.unwrap().unwrap();
    ws.send(WsMessage::text(json!({"type":"req","id":"1","method":"connect","params":{
        "minProtocol":4,"maxProtocol":4,"client":{"id":"test"},"role":"operator","auth":{"token":"secret-token"}}}).to_string()))
        .await
        .unwrap();
    let hello: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(hello["ok"], true, "{hello}");
    assert_eq!(hello["payload"]["type"], "hello-ok");
    assert_eq!(hello["payload"]["protocol"], 4);

    ws.send(WsMessage::text(
        json!({"type":"req","id":"2","method":"chat.send","params":{
        "sessionKey":"ws-session","message":"go","idempotencyKey":"run-1"}})
        .to_string(),
    ))
    .await
    .unwrap();
    let mut started = false;
    let mut tool_events = 0;
    let final_event = loop {
        let frame: Value =
            serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
        if frame["type"] == "res" && frame["id"] == "2" {
            assert_eq!(frame["payload"]["status"], "started");
            started = true;
        } else if frame["event"] == "agent" {
            tool_events += 1;
        } else if frame["event"] == "chat" {
            break frame;
        }
    };
    assert!(started);
    assert_eq!(tool_events, 2);
    assert_eq!(final_event["payload"]["state"], "final");
    assert_eq!(final_event["payload"]["runId"], "run-1");
    assert_eq!(
        final_event["payload"]["message"]["content"][0]["text"],
        "done: file written"
    );

    // Duplicate idempotency key does not start a second run.
    ws.send(WsMessage::text(
        json!({"type":"req","id":"3","method":"chat.send","params":{
        "sessionKey":"ws-session","message":"go","idempotencyKey":"run-1"}})
        .to_string(),
    ))
    .await
    .unwrap();
    let dup: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(dup["payload"]["status"], "duplicate");

    ws.send(WsMessage::text(
        json!({"type":"req","id":"4","method":"sessions.list","params":{}}).to_string(),
    ))
    .await
    .unwrap();
    let list: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(list["payload"]["sessions"][0]["key"], "ws-session");

    ws.send(WsMessage::text(
        json!({"type":"req","id":"5","method":"nope","params":{}}).to_string(),
    ))
    .await
    .unwrap();
    let unknown: Value =
        serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap();
    assert_eq!(unknown["error"]["code"], "INVALID_REQUEST");
}

#[tokio::test]
async fn gateway_http_chat_completions_requires_bearer() {
    let (_dir, agent, config) = setup(ProviderKind::Anthropic).await;
    let state = GatewayState::new(agent, &config, Some("tok".into()));
    let addr = spawn(gateway::router(state)).await;
    let client = reqwest::Client::new();
    let url = format!("http://{addr}/v1/chat/completions");
    let body = json!({ "model": "openclaw", "messages": [{ "role": "user", "content": "hi" }] });

    let unauthorized = client.post(&url).json(&body).send().await.unwrap();
    assert_eq!(unauthorized.status(), 401);

    let ok: Value = client
        .post(&url)
        .bearer_auth("tok")
        .json(&body)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok["choices"][0]["message"]["content"], "done: file written");
    assert_eq!(ok["object"], "chat.completion");

    let health: Value = client
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["ok"], true);
}

#[test]
fn bind_policy_refuses_public_without_auth() {
    assert!(gateway::check_bind("0.0.0.0", AuthMode::None, true).is_err());
    assert!(gateway::check_bind("0.0.0.0", AuthMode::Token, false).is_err());
    assert!(gateway::check_bind("0.0.0.0", AuthMode::Token, true).is_ok());
    assert!(gateway::check_bind("127.0.0.1", AuthMode::None, false).is_ok());
}

async fn next_json<S>(ws: &mut S) -> Value
where
    S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
        + Unpin,
{
    serde_json::from_str(&ws.next().await.unwrap().unwrap().into_text().unwrap()).unwrap()
}

#[tokio::test]
async fn gateway_refuses_foreign_origin_and_serves_the_chat_window() {
    let (_dir, agent, config) = setup(ProviderKind::Anthropic).await;
    let state = GatewayState::new(agent, &config, Some("x".repeat(40)));
    let addr = spawn(gateway::router(state)).await;

    // A page on another site cannot open the control socket in the user's browser.
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut request = format!("ws://{addr}/").into_client_request().unwrap();
    request
        .headers_mut()
        .insert("Origin", "https://evil.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(request).await.is_err());
    let mut same = format!("ws://{addr}/").into_client_request().unwrap();
    same.headers_mut()
        .insert("Origin", format!("http://{addr}").parse().unwrap());
    assert!(tokio_tungstenite::connect_async(same).await.is_ok());

    let client = reqwest::Client::new();
    for (path, kind) in [
        ("/", "text/html"),
        ("/app.js", "text/javascript"),
        ("/app.css", "text/css"),
    ] {
        let page = client
            .get(format!("http://{addr}{path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(page.status(), 200, "{path}");
        let headers = page.headers();
        assert!(
            headers["content-type"].to_str().unwrap().starts_with(kind),
            "{path}"
        );
        let csp = headers["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("script-src 'self'") && csp.contains("frame-ancestors 'none'"));
        assert_eq!(headers["x-frame-options"], "DENY");
        assert_eq!(headers["x-content-type-options"], "nosniff");
        let body = page.text().await.unwrap();
        if path == "/" {
            assert!(body.contains("/app.js") && !body.contains("<script>"));
        }
        if path == "/app.js" {
            assert!(!body.contains("innerHTML"));
        }
    }
}

#[tokio::test]
async fn gateway_asks_before_a_change_and_respects_the_answer() {
    let (dir, agent, config) = setup_with(ProviderKind::Anthropic, |config| {
        config.tools.require_approval = vec!["write".into()];
    })
    .await;
    let workspace = dir.path().join("workspace");
    let state = GatewayState::new(agent, &config, Some("y".repeat(40)));
    let addr = spawn(gateway::router(state)).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
        .await
        .unwrap();
    let _challenge = ws.next().await.unwrap().unwrap();
    ws.send(WsMessage::text(
        json!({"type":"req","id":"1","method":"connect","params":{
        "minProtocol":4,"maxProtocol":4,"role":"operator","auth":{"token":"y".repeat(40)}}})
        .to_string(),
    ))
    .await
    .unwrap();
    assert_eq!(next_json(&mut ws).await["ok"], true);

    for (round, approve) in [(1, false), (2, true)] {
        ws.send(WsMessage::text(
            json!({"type":"req","id":format!("send-{round}"),"method":"chat.send","params":{
            "sessionKey":format!("approval-{round}"),"message":"go","idempotencyKey":format!("run-a{round}")}})
            .to_string(),
        ))
        .await
        .unwrap();
        let request = loop {
            let frame = next_json(&mut ws).await;
            if frame["event"] == "approval.request" {
                break frame["payload"].clone();
            }
            assert_ne!(
                frame["event"], "chat",
                "the run ended without asking: {frame}"
            );
        };
        assert_eq!(request["tool"], "write");
        assert_eq!(request["runId"], format!("run-a{round}"));
        assert!(
            !workspace.join("out.txt").exists(),
            "written before the answer"
        );
        ws.send(WsMessage::text(
            json!({"type":"req","id":format!("ok-{round}"),"method":"approval.resolve",
            "params":{"id":request["id"],"approve":approve}})
            .to_string(),
        ))
        .await
        .unwrap();
        loop {
            let frame = next_json(&mut ws).await;
            if frame["event"] == "chat" {
                assert_eq!(frame["payload"]["state"], "final");
                break;
            }
        }
        assert_eq!(workspace.join("out.txt").exists(), approve, "round {round}");
    }

    // An unknown approval id is an error, not a silent yes.
    ws.send(WsMessage::text(
        json!({"type":"req","id":"z","method":"approval.resolve","params":{"id":"nope","approve":true}})
            .to_string(),
    ))
    .await
    .unwrap();
    let unknown = loop {
        let frame = next_json(&mut ws).await;
        if frame["id"] == "z" {
            break frame;
        }
    };
    assert_eq!(unknown["ok"], false);
}

#[tokio::test]
async fn falls_back_to_the_next_model_when_the_primary_cannot_answer() {
    let down = spawn(Router::new().route(
        "/v1/messages",
        post(|| async { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "overloaded") }),
    ))
    .await;
    let (dir, agent, _) = setup_with(ProviderKind::Anthropic, |config| {
        config.providers.insert(
            "down".into(),
            ProviderConfig {
                kind: ProviderKind::Anthropic,
                base_url: Some(format!("http://{down}")),
                api_key_env: Some("OPENCLAW_TEST_FAKE_KEY".into()),
            },
        );
        config.agent.model = "down/primary".into();
        config.agent.fallbacks = vec!["fake/model-1".into()];
    })
    .await;
    assert_eq!(agent.model_refs(), ["down/primary", "fake/model-1"]);
    let outcome = agent
        .run_turn("main", "write hola to out.txt", None, None)
        .await
        .unwrap();
    assert_eq!(outcome.text, "done: file written");
    assert!(dir.path().join("workspace/out.txt").exists());

    // A request the provider calls malformed is not retried elsewhere; with no fallback the
    // provider's own error comes back.
    let bad = spawn(Router::new().route(
        "/v1/messages",
        post(|| async { (axum::http::StatusCode::BAD_REQUEST, "bad request") }),
    ))
    .await;
    let (_dir, agent, _) = setup_with(ProviderKind::Anthropic, |config| {
        config.providers.insert(
            "bad".into(),
            ProviderConfig {
                kind: ProviderKind::Anthropic,
                base_url: Some(format!("http://{bad}")),
                api_key_env: Some("OPENCLAW_TEST_FAKE_KEY".into()),
            },
        );
        config.agent.model = "bad/primary".into();
        config.agent.fallbacks = vec!["fake/model-1".into()];
    })
    .await;
    let error = agent.run_turn("main", "hi", None, None).await.unwrap_err();
    assert!(format!("{error:#}").contains("HTTP 400"), "{error:#}");
}

#[tokio::test]
async fn kiosk_publishes_user_apps_as_sandboxed_documents() {
    let (dir, agent, config) = setup(ProviderKind::Anthropic).await;
    let app = dir.path().join("workspace/apps/notas");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("index.html"),
        "<h1>Notas</h1><script src=main.js></script>",
    )
    .unwrap();
    std::fs::write(app.join("main.js"), "1").unwrap();
    std::fs::write(
        app.join("app.json"),
        r#"{"name":"Notas","description":"apuntes"}"#,
    )
    .unwrap();
    let token = "k".repeat(40);
    let state = GatewayState::new(agent, &config, Some(token.clone()));
    let addr = spawn(gateway::router(state)).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: &str| client.get(format!("http://{addr}{path}")).send();

    // Not published yet: nothing is served.
    assert_eq!(get("/apps/notas/").await.unwrap().status(), 404);

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/"))
        .await
        .unwrap();
    let _challenge = ws.next().await.unwrap().unwrap();
    let mut call = async |id: &str, method: &str, params: Value| {
        ws.send(WsMessage::text(
            json!({"type":"req","id":id,"method":method,"params":params}).to_string(),
        ))
        .await
        .unwrap();
        next_json(&mut ws).await
    };
    let hello = call(
        "1",
        "connect",
        json!({"minProtocol":4,"maxProtocol":4,"role":"operator","auth":{"token":token}}),
    )
    .await;
    assert_eq!(hello["ok"], true);
    let list = call("2", "kiosk.list", json!({})).await;
    assert_eq!(list["payload"]["system"], Value::Null, "no broker here");
    assert_eq!(list["payload"]["mine"][0]["id"], "notas");
    assert_eq!(list["payload"]["mine"][0]["published"], false);
    let published = call(
        "3",
        "kiosk.publish",
        json!({"app":"notas","published":true}),
    )
    .await;
    assert_eq!(published["ok"], true);
    let bad = call("4", "kiosk.publish", json!({"app":"../x","published":true})).await;
    assert_eq!(bad["ok"], false);
    let unknown = call("5", "kiosk.set", json!({"app":"nope","enabled":true})).await;
    assert_eq!(unknown["ok"], false);

    let page = get("/apps/notas/").await.unwrap();
    assert_eq!(page.status(), 200);
    let csp = page.headers()["content-security-policy"].to_str().unwrap();
    assert!(csp.starts_with("sandbox allow-scripts") && !csp.contains("allow-same-origin"));
    assert!(page.text().await.unwrap().contains("Notas"));
    let script = get("/apps/notas/main.js").await.unwrap();
    assert!(
        script.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    assert_eq!(get("/apps/notas").await.unwrap().status(), 308);
    for blocked in [
        "/apps/notas/app.json",
        "/apps/notas/%2e%2e/%2e%2e/x",
        "/apps/NOTAS/",
    ] {
        assert_eq!(get(blocked).await.unwrap().status(), 404, "{blocked}");
    }

    // A sandboxed page's requests say `Origin: null`: the control socket refuses them.
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let mut sandboxed = format!("ws://{addr}/").into_client_request().unwrap();
    sandboxed
        .headers_mut()
        .insert("Origin", "null".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(sandboxed).await.is_err());
}
