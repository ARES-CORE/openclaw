//! MCP client: tools from Model Context Protocol servers the user lists in `mcp.servers`.
//!
//! Each server is a local command that speaks MCP (JSON-RPC 2.0, one message per line) on its
//! standard input and output. It is started on first use, with the same treatment as `exec`:
//! an empty environment except a fixed allowlist (plus the server's own `env` and `envFrom`),
//! its own process group, and, on Linux, Landlock confinement through `openclaw __sandbox-run`
//! (system directories read-only, its working directory and `writePaths` writable, `readPaths`
//! readable, everything else unreachable). Its tools reach the model as `mcp__<server>__<tool>`;
//! every call waits for the user's approval unless the tool is in the server's `trustedTools`.
//! A server that fails to start is skipped and retried a minute later; one that dies or stops
//! answering is restarted on the next call.

use crate::config::{McpConfig, McpServerConfig};
use crate::message::ToolSpec;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::Mutex;

/// Prefix of every MCP tool name the model sees.
pub const PREFIX: &str = "mcp__";
/// Protocol revision this client speaks.
pub const PROTOCOL_VERSION: &str = "2025-06-18";
/// Largest single message read from a server.
const MAX_MESSAGE: u64 = 8 * 1024 * 1024;
/// Largest tool result handed to the model.
const MAX_RESULT: usize = 64 * 1024;
/// Tool names are limited to 64 characters `[a-zA-Z0-9_-]` by the model APIs.
const MAX_TOOL_NAME: usize = 64;
const RETRY_AFTER: Duration = Duration::from_secs(60);
const MAX_LIST_PAGES: usize = 20;

#[derive(Clone, Debug)]
struct RemoteTool {
    exposed: String,
    remote: String,
    description: String,
    schema: Value,
}

struct Connection {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for Connection {
    fn drop(&mut self) {
        // The server and everything it started (its own process group).
        #[cfg(unix)]
        if let Some(pid) = self.child.id().and_then(|p| i32::try_from(p).ok()) {
            // SAFETY: kill(2) with a negative pid signals that process group; no memory involved.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
}

#[derive(Default)]
struct State {
    connection: Option<Connection>,
    /// The tool list needs fetching again (first start, or the server said it changed).
    stale: bool,
    retry_at: Option<Instant>,
}

struct Server {
    name: String,
    /// Validated `umask` from the config.
    umask: Option<u32>,
    config: McpServerConfig,
    state: Mutex<State>,
    /// Last tool list, readable while a call holds `state`.
    tools: RwLock<Vec<RemoteTool>>,
}

/// Parse an octal file creation mask ("007", "0027"); it must deny others write access.
pub fn parse_umask(text: &str) -> Result<u32> {
    let mask = u32::from_str_radix(text.trim(), 8)
        .ok()
        .filter(|mask| *mask <= 0o777)
        .with_context(|| format!("umask `{text}` is not an octal mask such as 007"))?;
    if mask & 0o002 == 0 {
        bail!("umask `{text}` would let other users write the server's files");
    }
    Ok(mask)
}

/// The configured MCP servers.
pub struct Mcp {
    servers: Vec<Server>,
    workspace: PathBuf,
    /// The `openclaw` binary that confines servers; `None` starts them unconfined.
    launcher: Option<PathBuf>,
}

/// Server names: lowercase letters, digits and dashes, 1 to 24 characters (no `_`, so the
/// `mcp__<server>__<tool>` name splits back unambiguously).
pub fn valid_server_name(name: &str) -> bool {
    (1..=24).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `mcp__<server>__<tool>` with every character outside `[a-zA-Z0-9_-]` as `_`, cut to 64.
fn exposed_name(server: &str, tool: &str) -> String {
    let mut name = format!("{PREFIX}{server}__");
    name.extend(tool.chars().map(|c| {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            c
        } else {
            '_'
        }
    }));
    name.truncate(MAX_TOOL_NAME);
    name
}

impl Mcp {
    pub fn new(config: &McpConfig, workspace: PathBuf, launcher: Option<PathBuf>) -> Self {
        let servers = config
            .servers
            .iter()
            .filter(|(_, server)| server.enabled)
            .filter_map(|(name, server)| {
                if !valid_server_name(name) {
                    tracing::warn!(
                        "mcp server `{name}` skipped: names are lowercase letters, digits and dashes"
                    );
                    return None;
                }
                if server.command.trim().is_empty() {
                    tracing::warn!("mcp server `{name}` skipped: no command");
                    return None;
                }
                let umask = match server.umask.as_deref().map(parse_umask).transpose() {
                    Ok(umask) => umask,
                    Err(error) => {
                        tracing::warn!("mcp server `{name}` skipped: {error}");
                        return None;
                    }
                };
                Some(Server {
                    name: name.clone(),
                    umask,
                    config: server.clone(),
                    state: Mutex::new(State {
                        stale: true,
                        ..State::default()
                    }),
                    tools: RwLock::new(Vec::new()),
                })
            })
            .collect();
        Self {
            servers,
            workspace,
            launcher,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// Tools of every server, starting the ones not running yet. A server that is busy with a call
    /// contributes its last known list; one that cannot start contributes nothing (logged).
    pub async fn specs(&self) -> Vec<ToolSpec> {
        let mut specs = Vec::new();
        for server in &self.servers {
            if let Ok(mut state) = server.state.try_lock()
                && let Err(error) = self.ensure(server, &mut state).await
            {
                tracing::warn!("mcp server `{}` unavailable: {error:#}", server.name);
            }
            let tools = server.tools.read().unwrap_or_else(|e| e.into_inner());
            specs.extend(tools.iter().map(|tool| ToolSpec {
                name: tool.exposed.clone().into(),
                description: tool.description.clone().into(),
                input_schema: tool.schema.clone(),
            }));
        }
        specs
    }

    fn find(&self, exposed: &str) -> Option<(&Server, String)> {
        let rest = exposed.strip_prefix(PREFIX)?;
        let (server_name, _) = rest.split_once("__")?;
        let server = self.servers.iter().find(|s| s.name == server_name)?;
        let tools = server.tools.read().unwrap_or_else(|e| e.into_inner());
        let remote = tools.iter().find(|t| t.exposed == exposed)?.remote.clone();
        Some((server, remote))
    }

    /// `Some(trusted)` for a tool this client knows: `trusted` when it runs without approval.
    pub fn trusted(&self, exposed: &str) -> Option<bool> {
        let (server, remote) = self.find(exposed)?;
        Some(server.config.trusted_tools.contains(&remote))
    }

    /// The server and remote tool behind an exposed name, for messages to the user.
    pub fn describe(&self, exposed: &str) -> Option<(String, String)> {
        self.find(exposed)
            .map(|(server, remote)| (server.name.clone(), remote))
    }

    /// Call a tool. `Err` goes back to the model as an error result.
    pub async fn call(&self, exposed: &str, input: &Value) -> Result<String> {
        let (server, remote) = self
            .find(exposed)
            .with_context(|| format!("unknown MCP tool `{exposed}`"))?;
        let arguments = match input {
            Value::Object(_) => input.clone(),
            Value::Null => json!({}),
            _ => bail!("the input of `{exposed}` must be a JSON object"),
        };
        let mut state = server.state.lock().await;
        self.ensure(server, &mut state).await?;
        let timeout = Duration::from_secs(server.config.timeout_secs.max(1));
        let connection = state
            .connection
            .as_mut()
            .context("the server is not running")?;
        let mut tools_changed = false;
        let outcome = tokio::time::timeout(
            timeout,
            request(
                connection,
                &mut tools_changed,
                "tools/call",
                json!({ "name": remote, "arguments": arguments }),
            ),
        )
        .await;
        if tools_changed {
            state.stale = true;
        }
        let result = match outcome {
            Ok(Ok(result)) => result,
            Ok(Err(error)) => {
                if error.downcast_ref::<Broken>().is_some() {
                    state.connection = None;
                    state.stale = true;
                }
                return Err(error);
            }
            Err(_) => {
                // A server that does not answer in time is restarted on the next call.
                state.connection = None;
                state.stale = true;
                bail!(
                    "the MCP server `{}` did not answer within {}s; it will be restarted",
                    server.name,
                    timeout.as_secs()
                );
            }
        };
        let (text, is_error) = render_result(&result);
        if is_error {
            bail!("{text}");
        }
        Ok(text)
    }

    /// Start the server and fetch its tools when needed.
    async fn ensure(&self, server: &Server, state: &mut State) -> Result<()> {
        if let Some(connection) = state.connection.as_mut()
            && matches!(connection.child.try_wait(), Ok(Some(_)) | Err(_))
        {
            tracing::warn!("mcp server `{}` exited; restarting", server.name);
            state.connection = None;
            state.stale = true;
        }
        if state.connection.is_some() && !state.stale {
            return Ok(());
        }
        if state.connection.is_none()
            && let Some(at) = state.retry_at
            && Instant::now() < at
        {
            bail!("start failed recently; retrying in a minute");
        }
        let timeout = Duration::from_secs(server.config.timeout_secs.max(1));
        let started = tokio::time::timeout(timeout, async {
            if state.connection.is_none() {
                state.connection = Some(self.start(server).await?);
            }
            let connection = state.connection.as_mut().expect("just started");
            list_tools(&server.name, connection).await
        })
        .await
        .unwrap_or_else(|_| Err(anyhow!("no answer within {}s", timeout.as_secs())));
        match started {
            Ok(tools) => {
                *server.tools.write().unwrap_or_else(|e| e.into_inner()) = tools;
                state.stale = false;
                state.retry_at = None;
                Ok(())
            }
            Err(error) => {
                state.connection = None;
                state.stale = true;
                state.retry_at = Some(Instant::now() + RETRY_AFTER);
                Err(error)
            }
        }
    }

    async fn start(&self, server: &Server) -> Result<Connection> {
        let config = &server.config;
        let cwd = config.cwd.clone().unwrap_or_else(|| self.workspace.clone());
        tokio::fs::create_dir_all(&cwd)
            .await
            .with_context(|| format!("cannot create {}", cwd.display()))?;
        let mut cmd = match (&self.launcher, config.sandbox, cfg!(target_os = "linux")) {
            (Some(launcher), true, true) => {
                let mut c = tokio::process::Command::new(launcher);
                c.arg(crate::sandbox::RUN_ARG).arg("--cwd").arg(&cwd);
                for path in existing(&config.read_paths) {
                    c.arg("--ro").arg(path);
                }
                for path in existing(&config.write_paths) {
                    c.arg("--rw").arg(path);
                }
                c.arg("--").arg(&config.command).args(&config.args);
                c
            }
            _ => {
                let mut c = tokio::process::Command::new(&config.command);
                c.args(&config.args);
                c
            }
        };
        cmd.env_clear();
        if !cfg!(windows) {
            cmd.env("PATH", crate::sandbox::SAFE_PATH)
                .env("HOME", &cwd)
                .env("TMPDIR", "/tmp");
        }
        for name in crate::sandbox::PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        for (name, value) in &config.env {
            cmd.env(name, value);
        }
        for name in &config.env_from {
            match std::env::var_os(name) {
                Some(value) => {
                    cmd.env(name, value);
                }
                None => tracing::warn!(
                    "mcp server `{}`: variable {name} (envFrom) is not set",
                    server.name
                ),
            }
        }
        cmd.current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(unix)]
        if let Some(mask) = server.umask {
            // SAFETY: umask(2) is async-signal-safe and touches no memory of the parent.
            unsafe {
                cmd.pre_exec(move || {
                    libc::umask(mask as libc::mode_t);
                    Ok(())
                });
            }
        }
        let mut child = cmd
            .spawn()
            .with_context(|| format!("cannot start `{}`", config.command))?;
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("no stdout")?);
        if let Some(stderr) = child.stderr.take() {
            let name = server.name.clone();
            tokio::spawn(log_stderr(name, stderr));
        }
        let mut connection = Connection {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let info = request(
            &mut connection,
            &mut false,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "openclaw", "version": env!("CARGO_PKG_VERSION") },
            }),
        )
        .await
        .context("initialize failed")?;
        let field = |pointer: &str| {
            info.pointer(pointer)
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string()
        };
        let (name, version, protocol) = (
            field("/serverInfo/name"),
            field("/serverInfo/version"),
            field("/protocolVersion"),
        );
        tracing::info!(
            "mcp server `{}` started: {name} {version} (protocol {protocol})",
            server.name
        );
        send(
            &mut connection,
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await?;
        Ok(connection)
    }
}

fn existing(paths: &[PathBuf]) -> impl Iterator<Item = &Path> {
    paths.iter().map(PathBuf::as_path).filter(|path| {
        let ok = path.exists();
        if !ok {
            tracing::warn!("mcp: {} does not exist; not granted", path.display());
        }
        ok
    })
}

async fn log_stderr(name: String, stderr: tokio::process::ChildStderr) {
    let mut lines = BufReader::new(stderr.take(MAX_MESSAGE)).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!("mcp `{name}`: {}", clip_chars(&line, 500));
    }
}

/// The connection cannot be used any more (closed, garbled): restart the server.
#[derive(Debug)]
struct Broken(String);

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for Broken {}

async fn send(connection: &mut Connection, message: &Value) -> Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    connection
        .stdin
        .write_all(&line)
        .await
        .map_err(|e| Broken(format!("cannot write to the server: {e}")))?;
    connection
        .stdin
        .flush()
        .await
        .map_err(|e| Broken(format!("cannot write to the server: {e}")))?;
    Ok(())
}

async fn read_message(connection: &mut Connection) -> Result<Value> {
    loop {
        let mut line = Vec::new();
        let read = (&mut connection.stdout)
            .take(MAX_MESSAGE + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|e| Broken(format!("cannot read from the server: {e}")))?;
        if read == 0 {
            return Err(Broken("the server closed its output".into()).into());
        }
        if line.len() as u64 > MAX_MESSAGE {
            return Err(Broken("the server sent a message larger than 8 MiB".into()).into());
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        return serde_json::from_str(text)
            .map_err(|e| Broken(format!("the server sent invalid JSON: {e}")).into());
    }
}

/// Send a request and wait for its response, answering the server's own requests (`ping`) and
/// noting notifications on the way. `tools_changed` is set when the server says its tools changed.
async fn request(
    connection: &mut Connection,
    tools_changed: &mut bool,
    method: &str,
    params: Value,
) -> Result<Value> {
    let id = connection.next_id;
    connection.next_id += 1;
    send(
        connection,
        &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
    )
    .await?;
    loop {
        let message = read_message(connection).await?;
        if let Some(incoming) = message.get("method").and_then(Value::as_str) {
            match message.get("id") {
                Some(request_id) => {
                    let reply = if incoming == "ping" {
                        json!({ "jsonrpc": "2.0", "id": request_id, "result": {} })
                    } else {
                        json!({
                            "jsonrpc": "2.0",
                            "id": request_id,
                            "error": { "code": -32601, "message": "not supported by this client" }
                        })
                    };
                    send(connection, &reply).await?;
                }
                None => {
                    if incoming == "notifications/tools/list_changed" {
                        *tools_changed = true;
                    }
                }
            }
            continue;
        }
        if message.get("id").and_then(Value::as_u64) != Some(id) {
            continue;
        }
        if let Some(error) = message.get("error") {
            bail!(
                "the MCP server refused `{method}`: {}",
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
            );
        }
        return Ok(message.get("result").cloned().unwrap_or(Value::Null));
    }
}

async fn list_tools(server: &str, connection: &mut Connection) -> Result<Vec<RemoteTool>> {
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut changed = false;
    for _ in 0..MAX_LIST_PAGES {
        let params = match &cursor {
            Some(cursor) => json!({ "cursor": cursor }),
            None => json!({}),
        };
        let page = request(connection, &mut changed, "tools/list", params).await?;
        for tool in page
            .get("tools")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(remote) = tool.get("name").and_then(Value::as_str) else {
                continue;
            };
            let exposed = exposed_name(server, remote);
            if tools.iter().any(|t: &RemoteTool| t.exposed == exposed) {
                tracing::warn!("mcp server `{server}`: tool `{remote}` skipped (name clash)");
                continue;
            }
            let mut schema = tool
                .get("inputSchema")
                .cloned()
                .filter(Value::is_object)
                .unwrap_or_else(|| json!({ "type": "object" }));
            if schema.get("type").is_none() {
                schema["type"] = json!("object");
            }
            let description = tool
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            tools.push(RemoteTool {
                exposed,
                remote: remote.to_string(),
                description: format!(
                    "[MCP {server}] {}",
                    clip_chars(
                        if description.is_empty() {
                            remote
                        } else {
                            description
                        },
                        2000
                    )
                ),
                schema,
            });
        }
        cursor = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(String::from);
        if cursor.is_none() {
            break;
        }
    }
    Ok(tools)
}

/// Text of a `tools/call` result and whether the server marked it an error.
fn render_result(result: &Value) -> (String, bool) {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut parts = Vec::new();
    for item in result
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        let part = match kind {
            "text" => item
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            "image" | "audio" => format!(
                "[{kind} {}, {} bytes en base64 no mostrados]",
                item.get("mimeType").and_then(Value::as_str).unwrap_or("?"),
                item.get("data").and_then(Value::as_str).map_or(0, str::len)
            ),
            "resource" => item
                .pointer("/resource/text")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| {
                    format!(
                        "[recurso {}]",
                        item.pointer("/resource/uri")
                            .and_then(Value::as_str)
                            .unwrap_or("?")
                    )
                }),
            "resource_link" => format!(
                "[enlace {}]",
                item.get("uri").and_then(Value::as_str).unwrap_or("?")
            ),
            _ => item.to_string(),
        };
        parts.push(part);
    }
    if parts.is_empty()
        && let Some(structured) = result.get("structuredContent")
    {
        parts.push(structured.to_string());
    }
    let mut text = parts.join("\n");
    if text.is_empty() {
        text = if is_error {
            "the tool failed without a message".into()
        } else {
            "[sin contenido]".into()
        };
    }
    if text.len() > MAX_RESULT {
        let mut cut = MAX_RESULT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let dropped = text.len() - cut;
        text.truncate(cut);
        text.push_str(&format!("\n[truncated {dropped} bytes]"));
    }
    (text, is_error)
}

fn clip_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn umask_must_close_files_to_others() {
        assert_eq!(parse_umask("007").unwrap(), 0o007);
        assert_eq!(parse_umask("0027").unwrap(), 0o027);
        assert!(parse_umask("000").is_err());
        assert!(parse_umask("020").is_err());
        assert!(parse_umask("1777").is_err());
        assert!(parse_umask("abc").is_err());
    }

    #[test]
    fn names() {
        assert!(valid_server_name("reaper") && valid_server_name("my-srv2"));
        assert!(!valid_server_name("a_b") && !valid_server_name("") && !valid_server_name("A"));
        assert_eq!(
            exposed_name("reaper", "get.status"),
            "mcp__reaper__get_status"
        );
        assert_eq!(exposed_name("x", &"a".repeat(100)).len(), MAX_TOOL_NAME);
    }

    #[test]
    fn results_render_as_text() {
        let (text, error) = render_result(&json!({
            "content": [
                {"type": "text", "text": "hola"},
                {"type": "image", "mimeType": "image/png", "data": "AAAA"},
                {"type": "resource", "resource": {"uri": "file:///x", "text": "dentro"}}
            ]
        }));
        assert!(!error);
        assert_eq!(
            text,
            "hola\n[image image/png, 4 bytes en base64 no mostrados]\ndentro"
        );
        let (text, error) = render_result(&json!({"content": [], "isError": true}));
        assert!(error && text.contains("failed"));
        let (text, _) = render_result(&json!({"structuredContent": {"a": 1}}));
        assert_eq!(text, r#"{"a":1}"#);
        let (text, _) =
            render_result(&json!({"content": [{"type": "text", "text": "x".repeat(70_000)}]}));
        assert!(text.len() < MAX_RESULT + 100 && text.contains("[truncated"));
    }
}
