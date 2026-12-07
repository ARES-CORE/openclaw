//! MCP client against a real MCP server process (tests/fixtures/mcp_server.py), directly and
//! through the agent loop with the approval rules.

use axum::routing::post;
use axum::{Json, Router};
use openclaw::agent::Agent;
use openclaw::approval::{ApprovalRequest, Approver};
use openclaw::config::{Config, McpConfig, McpServerConfig, Paths, ProviderConfig, ProviderKind};
use openclaw::mcp::Mcp;
use openclaw::store::Store;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn fixture() -> String {
    format!(
        "{}/tests/fixtures/mcp_server.py",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn server(adjust: impl FnOnce(&mut McpServerConfig)) -> McpConfig {
    let mut server = McpServerConfig {
        command: "python3".into(),
        args: vec![fixture()],
        sandbox: false,
        timeout_secs: 3,
        ..McpServerConfig::default()
    };
    adjust(&mut server);
    let mut config = McpConfig::default();
    config.servers.insert("test".into(), server);
    config
}

#[tokio::test]
async fn lists_calls_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: test-only variables, set once with fixed values.
    unsafe {
        std::env::set_var("OPENCLAW_TEST_MCP_SECRET", "hidden-value");
        std::env::set_var("OPENCLAW_TEST_MCP_PASSED", "passed-value");
    }
    let mcp = Mcp::new(
        &server(|s| {
            s.env.insert("PLAIN".into(), "plain-value".into());
            s.env_from = vec!["OPENCLAW_TEST_MCP_PASSED".into()];
            s.umask = Some("027".into());
        }),
        dir.path().to_path_buf(),
        None,
    );
    let names: Vec<String> = mcp
        .specs()
        .await
        .iter()
        .map(|s| s.name.to_string())
        .collect();
    assert_eq!(
        names,
        [
            "mcp__test__echo",
            "mcp__test__fail",
            "mcp__test__slow",
            "mcp__test__crash",
            "mcp__test__read_file",
            "mcp__test__write_file",
            "mcp__test__env",
            "mcp__test__umask"
        ]
    );

    // A request from the server (ping) and a notification arrive before the answer.
    let out = mcp
        .call("mcp__test__echo", &json!({"text": "hola"}))
        .await
        .unwrap();
    assert_eq!(out, "echo: hola");
    let error = mcp.call("mcp__test__fail", &json!({})).await.unwrap_err();
    assert!(error.to_string().contains("it broke"), "{error:#}");

    // Only the allowlisted environment, the server's `env` and `envFrom` reach it.
    for (name, value) in [
        ("OPENCLAW_TEST_MCP_SECRET", "<unset>"),
        ("PLAIN", "plain-value"),
        ("OPENCLAW_TEST_MCP_PASSED", "passed-value"),
    ] {
        let out = mcp
            .call("mcp__test__env", &json!({ "name": name }))
            .await
            .unwrap();
        assert_eq!(out, value, "{name}");
    }

    // The configured file creation mask reaches the server.
    assert_eq!(
        mcp.call("mcp__test__umask", &json!({})).await.unwrap(),
        "027"
    );

    // A server that stops answering is killed; the next call starts a fresh one.
    let error = mcp.call("mcp__test__slow", &json!({})).await.unwrap_err();
    assert!(error.to_string().contains("did not answer"), "{error:#}");
    assert_eq!(
        mcp.call("mcp__test__echo", &json!({"text": "again"}))
            .await
            .unwrap(),
        "echo: again"
    );

    // A server that dies mid-call is restarted on the next call.
    assert!(mcp.call("mcp__test__crash", &json!({})).await.is_err());
    assert_eq!(
        mcp.call("mcp__test__echo", &json!({"text": "back"}))
            .await
            .unwrap(),
        "echo: back"
    );

    assert!(mcp.call("mcp__test__nope", &json!({})).await.is_err());
    assert!(mcp.call("mcp__test__echo", &json!("text")).await.is_err());
}

#[tokio::test]
async fn a_server_that_cannot_start_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mcp = Mcp::new(
        &server(|s| s.command = "/nonexistent/mcp-server".into()),
        dir.path().to_path_buf(),
        None,
    );
    assert!(mcp.specs().await.is_empty());
    // Invalid names are not started at all.
    let mut config = McpConfig::default();
    config.servers.insert(
        "Bad_Name".into(),
        McpServerConfig {
            command: "python3".into(),
            ..McpServerConfig::default()
        },
    );
    assert!(Mcp::new(&config, dir.path().to_path_buf(), None).is_empty());
    // A mask that leaves files writable by others is refused.
    assert!(
        !Mcp::new(
            &server(|s| s.umask = Some("002".into())),
            dir.path().to_path_buf(),
            None
        )
        .is_empty()
    );
    assert!(
        Mcp::new(
            &server(|s| s.umask = Some("000".into())),
            dir.path().to_path_buf(),
            None
        )
        .is_empty()
    );
    assert!(
        Mcp::new(
            &server(|s| s.umask = Some("9".into())),
            dir.path().to_path_buf(),
            None
        )
        .is_empty()
    );
}

/// Whether `openclaw __sandbox-run` can enforce Landlock on this kernel.
fn landlock_enforced(launcher: &Path, cwd: &Path) -> bool {
    let out = std::process::Command::new(launcher)
        .args([openclaw::sandbox::RUN_ARG, "--cwd"])
        .arg(cwd)
        .args(["--", "/bin/true"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    !String::from_utf8_lossy(&out.stderr).contains(openclaw::sandbox::NOT_ENFORCED)
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn servers_are_confined_like_exec() {
    // Outside /tmp, which the sandbox leaves writable.
    let state = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let workspace = state.path().join("workspace");
    let granted = state.path().join("granted");
    let shared = state.path().join("shared");
    for dir in [&workspace, &granted, &shared] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(state.path().join("gateway.token"), "secret-token").unwrap();
    std::fs::write(shared.join("notes.txt"), "shared-notes").unwrap();
    let launcher = PathBuf::from(env!("CARGO_BIN_EXE_openclaw"));
    if !landlock_enforced(&launcher, &workspace) {
        eprintln!("Landlock is not available on this kernel; confinement not checked");
        return;
    }
    let fixture_dir = PathBuf::from(fixture()).parent().unwrap().to_path_buf();
    let mcp = Mcp::new(
        &server(|s| {
            s.sandbox = true;
            s.read_paths = vec![fixture_dir, shared.clone()];
            s.write_paths = vec![granted.clone()];
        }),
        workspace.clone(),
        Some(launcher),
    );
    assert!(!mcp.specs().await.is_empty(), "the confined server started");
    let read = |path: PathBuf| {
        let mcp = &mcp;
        async move {
            mcp.call(
                "mcp__test__read_file",
                &json!({"path": path.display().to_string()}),
            )
            .await
        }
    };
    let write = |path: PathBuf| {
        let mcp = &mcp;
        async move {
            mcp.call(
                "mcp__test__write_file",
                &json!({"path": path.display().to_string()}),
            )
            .await
        }
    };
    assert_eq!(
        read(shared.join("notes.txt")).await.unwrap(),
        "shared-notes"
    );
    let error = read(state.path().join("gateway.token")).await.unwrap_err();
    assert!(error.to_string().contains("denied"), "{error:#}");
    assert!(write(granted.join("a")).await.is_ok());
    assert!(write(workspace.join("b")).await.is_ok());
    assert!(write(shared.join("c")).await.is_err());
    assert!(write(state.path().join("escaped")).await.is_err());
    assert!(!state.path().join("escaped").exists());
}

/// Fake model: asks for the tool named in the user's message, then reports the tool result.
async fn fake_model(Json(body): Json<Value>) -> Json<Value> {
    let messages = body["messages"].as_array().unwrap();
    let last = messages.last().unwrap();
    if let Some(result) = last["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "tool_result"))
    {
        let text = result["content"]
            .as_str()
            .map(String::from)
            .unwrap_or_else(|| result["content"].to_string());
        return Json(json!({
            "content": [{ "type": "text", "text": format!("result: {text}") }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        }));
    }
    let tool = last["content"]
        .as_array()
        .and_then(|blocks| blocks.first())
        .and_then(|b| b["text"].as_str())
        .or_else(|| last["content"].as_str())
        .unwrap()
        .to_string();
    let offered = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == tool.as_str());
    assert!(offered, "the model was offered {tool}");
    Json(json!({
        "content": [{ "type": "tool_use", "id": "m1", "name": tool, "input": { "text": "hola" } }],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 1, "output_tokens": 1 }
    }))
}

#[tokio::test]
async fn agent_asks_before_an_mcp_call_unless_the_tool_is_trusted() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().route("/v1/messages", post(fake_model)),
        )
        .await
        .unwrap()
    });
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::from_state_dir(dir.path().to_path_buf());
    paths.ensure_state_dir().unwrap();
    let mut config = Config::default();
    config.providers.insert(
        "fake".into(),
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            base_url: Some(format!("http://{addr}")),
            api_key_env: Some("OPENCLAW_TEST_FAKE_KEY".into()),
        },
    );
    // SAFETY: tests only set this fixed test-only variable to the same value.
    unsafe { std::env::set_var("OPENCLAW_TEST_FAKE_KEY", "test-key") };
    config.agent.model = "fake/m".into();
    config.tools.sandbox_exec = false;
    config.mcp = server(|s| s.trusted_tools = vec!["echo".into()]);
    // `fail` asks; make a second server whose `echo` is not trusted.
    config.mcp.servers.insert(
        "strict".into(),
        McpServerConfig {
            command: "python3".into(),
            args: vec![fixture()],
            sandbox: false,
            timeout_secs: 3,
            ..McpServerConfig::default()
        },
    );
    let agent = Agent::new(config, &paths, Store::open(&paths.database).unwrap(), None).unwrap();

    let asked: Arc<Mutex<Vec<ApprovalRequest>>> = Arc::default();
    let approver = |answer: bool| -> Approver {
        let asked = asked.clone();
        Arc::new(move |request| {
            asked.lock().unwrap().push(request);
            Box::pin(async move { answer })
        })
    };

    // Trusted: runs without asking.
    let outcome = agent
        .run_turn("t1", "mcp__test__echo", None, Some(approver(false)))
        .await
        .unwrap();
    assert_eq!(outcome.text, "result: echo: hola");
    assert!(asked.lock().unwrap().is_empty());

    // Not trusted: declined → the server is never called.
    let outcome = agent
        .run_turn("t2", "mcp__strict__echo", None, Some(approver(false)))
        .await
        .unwrap();
    assert!(outcome.text.contains("declined"), "{}", outcome.text);
    {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].summary.contains("echo") && asked[0].summary.contains("strict"),
            "{}",
            asked[0].summary
        );
    }

    // Approved → it runs.
    let outcome = agent
        .run_turn("t3", "mcp__strict__echo", None, Some(approver(true)))
        .await
        .unwrap();
    assert_eq!(outcome.text, "result: echo: hola");

    // Nobody to ask → refused.
    let outcome = agent
        .run_turn("t4", "mcp__strict__echo", None, None)
        .await
        .unwrap();
    assert!(outcome.text.contains("approval"), "{}", outcome.text);
}
