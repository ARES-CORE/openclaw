//! The `exec` sandbox with the real `openclaw` binary as launcher.
#![cfg(target_os = "linux")]

use openclaw::apps::AppsContext;
use openclaw::tools::{ToolContext, run};
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

fn ctx(workspace: PathBuf) -> ToolContext {
    ToolContext {
        apps: AppsContext {
            access_dir: workspace.join("no-access"),
            broker_socket: workspace.join("no-broker.sock"),
        },
        workspace,
        confine: true,
        exec_timeout: Duration::from_secs(20),
        deny: vec![],
        sandbox: Some(PathBuf::from(env!("CARGO_BIN_EXE_openclaw"))),
    }
}

#[tokio::test]
async fn exec_is_confined_to_the_workspace() {
    // Outside /tmp, which the sandbox leaves writable.
    let state = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let workspace = state.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(state.path().join("gateway.token"), "secret-token").unwrap();
    let ctx = ctx(workspace.clone());

    let out = run(
        "exec",
        &json!({"command": "echo ok > inside.txt && cat inside.txt && head -c 3 /etc/hostname >/dev/null && echo sys-read"}),
        &ctx,
    )
    .await
    .unwrap();
    assert!(
        out.contains("exit code: 0") && out.contains("ok") && out.contains("sys-read"),
        "{out}"
    );

    let out = run(
        "exec",
        &json!({"command": format!("cat {}/gateway.token; touch {}/escaped", state.path().display(), state.path().display())}),
        &ctx,
    )
    .await
    .unwrap();
    if out.contains(openclaw::sandbox::NOT_ENFORCED) {
        eprintln!("Landlock is not available on this kernel; confinement not checked: {out}");
        return;
    }
    assert!(!out.contains("secret-token"), "{out}");
    assert!(!state.path().join("escaped").exists(), "{out}");
}
