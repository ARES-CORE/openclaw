//! Actions that wait for the user's go-ahead.
//!
//! The agent asks before it changes the system: running a shell command (`exec`), starting or
//! stopping an app, repairing the system, and any tool listed in `tools.requireApproval`.
//! Calls to MCP server tools ask too, unless the tool is in the server's `trustedTools`.
//! The chat window (Gateway) and the Telegram bot show the request with Aprobar / Rechazar;
//! `openclaw chat` asks on the terminal. Where nobody can answer (`openclaw agent -m` without a terminal, the HTTP endpoint),
//! the action is refused and the model is told to ask the user in the chat window.
//! `tools.autoApprove` turns the built-in rules off (the user's own list still applies).

use crate::config::ToolsConfig;
use serde::Serialize;
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalRequest {
    pub tool: String,
    pub input: Value,
    /// One line for the person, in their words: what will happen.
    pub summary: String,
}

/// Answers an approval request: `true` to go ahead.
pub type Approver =
    Arc<dyn Fn(ApprovalRequest) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

/// `Some(summary)` when this call needs the user's approval.
pub fn needs_approval(name: &str, input: &Value, tools: &ToolsConfig) -> Option<String> {
    let listed = tools.require_approval.iter().any(|tool| tool == name);
    let built_in = match name {
        "exec" => Some(format!(
            "Ejecutar el comando: {}",
            input.get("command").and_then(Value::as_str).unwrap_or("")
        )),
        "apps" => match (
            input.get("action").and_then(Value::as_str),
            input.get("app").and_then(Value::as_str),
        ) {
            (Some("enable"), Some(app)) => Some(format!(
                "Activar la app {app} (descarga y arranca; la primera vez tarda minutos)"
            )),
            (Some("disable"), Some(app)) => {
                Some(format!("Parar la app {app} (sus datos se conservan)"))
            }
            _ => None,
        },
        "system" => (input.get("action").and_then(Value::as_str) == Some("repair")).then(|| {
            "Reparar el sistema: reiniciar servicios caídos, liberar disco, corregir permisos"
                .to_string()
        }),
        _ => None,
    };
    match built_in {
        Some(summary) if !tools.auto_approve => Some(summary),
        _ if listed => Some(format!("Usar la herramienta {name} con {}", preview(input))),
        _ => None,
    }
}

/// `Some(summary)` when a call to an MCP tool needs the user's approval: always, like `exec`,
/// unless the tool is in its server's `trustedTools` or `tools.autoApprove` is on (a tool the user
/// lists in `tools.requireApproval` still asks).
pub fn mcp_needs_approval(
    name: &str,
    server: &str,
    remote: &str,
    trusted: bool,
    input: &Value,
    tools: &ToolsConfig,
) -> Option<String> {
    let listed = tools.require_approval.iter().any(|tool| tool == name);
    (listed || !(trusted || tools.auto_approve)).then(|| {
        format!(
            "Usar la herramienta {remote} del servidor MCP {server} con {}",
            preview(input)
        )
    })
}

fn preview(input: &Value) -> String {
    let text = input.to_string();
    if text.chars().count() <= 200 {
        return text;
    }
    let cut: String = text.chars().take(200).collect();
    format!("{cut}…")
}

/// The tool result the model gets when the user declines.
pub const DECLINED: &str = "the user declined this action; ask them what they want to do instead";

/// The tool result the model gets when nobody can approve.
pub const NO_APPROVER: &str = "this action needs the user's approval and nobody can answer here; \
     tell the user to ask for it from the chat window (https://<host>:18789/), the Telegram bot or \
     `openclaw chat`";

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn built_in_rules_and_overrides() {
        let mut tools = ToolsConfig::default();
        assert!(needs_approval("exec", &json!({"command": "ls"}), &tools).is_some());
        assert!(
            needs_approval(
                "apps",
                &json!({"action": "enable", "app": "univer"}),
                &tools
            )
            .is_some()
        );
        assert!(needs_approval("apps", &json!({"action": "list"}), &tools).is_none());
        assert!(needs_approval("system", &json!({"action": "repair"}), &tools).is_some());
        assert!(needs_approval("system", &json!({"action": "check"}), &tools).is_none());
        assert!(needs_approval("read", &json!({"path": "a"}), &tools).is_none());
        tools.auto_approve = true;
        assert!(needs_approval("exec", &json!({"command": "ls"}), &tools).is_none());
        assert!(mcp_needs_approval("mcp__r__x", "r", "x", false, &json!({}), &tools).is_none());
        tools.auto_approve = false;
        assert!(mcp_needs_approval("mcp__r__x", "r", "x", false, &json!({}), &tools).is_some());
        assert!(mcp_needs_approval("mcp__r__x", "r", "x", true, &json!({}), &tools).is_none());
        tools.auto_approve = true;
        tools.require_approval = vec!["write".into(), "exec".into(), "mcp__r__x".into()];
        assert!(mcp_needs_approval("mcp__r__x", "r", "x", true, &json!({}), &tools).is_some());
        assert!(needs_approval("write", &json!({"path": "a"}), &tools).is_some());
        assert!(needs_approval("exec", &json!({"command": "ls"}), &tools).is_some());
    }
}
