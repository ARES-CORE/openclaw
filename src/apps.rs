//! Tools for the optional system apps (Engram, Invoice Ninja, Supabase, Univer).
//!
//! * `apps` manages them through the root broker (`openclaw-apps-broker.socket`): a Unix socket that
//!   accepts one line per connection from a fixed set (`list`, `status <app>`, `enable <app>`,
//!   `disable <app>`). Deleting data and reading credentials are not part of that set.
//! * `system` asks the same broker for the whole-system diagnosis (`doctor`) or its repair
//!   (`repair`): failed services, disk, memory, time, packages, TLS, permissions, apps.
//! * Each app with an API gets its own tool once `openclaw-apps` has granted OpenClaw access: a
//!   root-owned file `<access_dir>/<app>.json` (group `openclaw`, mode 0640) with the app's loopback
//!   address and the credentials of the account made for OpenClaw. The credentials are added to the
//!   request here and never reach the model: only the HTTP status and the body come back.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::message::ToolSpec;

pub const DEFAULT_ACCESS_DIR: &str = "/var/lib/openclaw-access";
pub const DEFAULT_BROKER_SOCKET: &str = "/run/openclaw-apps.sock";

pub const APPS: [&str; 6] = [
    "engram",
    "invoiceninja",
    "ollama",
    "searxng",
    "supabase",
    "univer",
];
const MAX_OUTPUT: usize = 64 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
/// `enable` pulls images (and builds Engram) on first use.
const ENABLE_TIMEOUT: Duration = Duration::from_secs(3600);
const BROKER_TIMEOUT: Duration = Duration::from_secs(120);
/// `repair` may vacuum the journal, prune images and restart several services.
const REPAIR_TIMEOUT: Duration = Duration::from_secs(1800);
/// Last line the broker writes: the exit code of `openclaw-apps`.
const EXIT_MARKER: &str = "openclaw-apps-exit: ";

#[derive(Clone, Debug)]
pub struct AppsContext {
    pub access_dir: PathBuf,
    pub broker_socket: PathBuf,
}

impl AppsContext {
    pub fn from_config(tools: &crate::config::ToolsConfig) -> Self {
        Self {
            access_dir: tools.apps_access_dir.clone(),
            broker_socket: tools.apps_broker_socket.clone(),
        }
    }
}

/// An app reachable through its HTTP API.
struct ApiApp {
    tool: &'static str,
    description: &'static str,
    /// Paths the tool may call; anything else is refused before a request is made.
    prefixes: &'static [&'static str],
    /// Request headers the model may set (credentials come only from the access file).
    headers: &'static [&'static str],
}

const API_APPS: [ApiApp; 3] = [
    ApiApp {
        tool: "supabase",
        description: "Call the local Supabase (Postgres database) with the service_role key, which bypasses \
            row level security. /rest/v1/<table> is PostgREST (filters in `query`, e.g. {\"select\":\"*\",\"id\":\"eq.1\"}; \
            send header Prefer: return=representation to get written rows back); /rest/v1/rpc/<function> calls SQL \
            functions; POST /pg/query with body {\"query\":\"<SQL>\"} runs SQL (DDL included); /storage/v1/ is file storage; \
            /auth/v1/admin/users manages users.",
        prefixes: &[
            "/rest/v1/",
            "/pg/",
            "/storage/v1/",
            "/auth/v1/",
            "/functions/v1/",
            "/graphql/v1",
        ],
        headers: &[
            "prefer",
            "range",
            "accept-profile",
            "content-profile",
            "accept",
        ],
    },
    ApiApp {
        tool: "invoiceninja",
        description: "Call the local Invoice Ninja (invoicing) REST API v5 as its administrator. Paths start with \
            /api/v1/: clients, invoices, quotes, payments, products, expenses, vendors, tasks, projects. Lists take \
            `query` filters such as {\"per_page\":\"20\",\"filter\":\"text\"}; creating is POST, updating is PUT \
            /api/v1/<entity>/<id>; /api/v1/invoices/<id>/email sends an invoice.",
        prefixes: &["/api/v1/"],
        headers: &[],
    },
    ApiApp {
        tool: "engram",
        description: "Call the local Engram (memory: markdown notes with semantic search) with OpenClaw's API key. \
            POST /api/search {\"query\":\"...\",\"limit\":5} finds notes; GET /api/notes/<path> reads one; POST \
            /api/notes {\"path\":\"Folder/Note.md\",\"content\":\"...\",\"tags\":[]} creates or updates; POST \
            /api/notes/append appends; GET /api/vault/tree lists everything; GET /api/openapi describes the whole API.",
        prefixes: &["/api/"],
        headers: &[],
    },
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Access {
    base_url: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
}

fn access_file(ctx: &AppsContext, tool: &str) -> PathBuf {
    ctx.access_dir.join(format!("{tool}.json"))
}

fn api_app(tool: &str) -> Option<&'static ApiApp> {
    API_APPS.iter().find(|app| app.tool == tool)
}

/// Tool names this module handles, whether or not they are available right now.
pub fn handles(name: &str) -> bool {
    name == "apps" || name == "system" || api_app(name).is_some()
}

/// Specs of the tools usable right now: `apps` when the broker socket exists, each API tool when
/// its app has granted access.
pub fn specs(ctx: &AppsContext) -> Vec<ToolSpec> {
    let mut specs = Vec::new();
    if ctx.broker_socket.exists() {
        specs.push(ToolSpec {
            name: "apps".into(),
            description: "Manage the optional system apps: engram (memory), invoiceninja (invoicing), ollama \
                (local model: your offline fallback), searxng (web search: gives you `web_search`), supabase \
                (database), univer (office: sheets and documents in the browser). `list` shows each app and its \
                state; `status` details one; `enable` installs and starts it (first time: several minutes) and \
                gives this agent its own tool for it; `disable` stops it and keeps its data.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["list", "status", "enable", "disable"] },
                    "app": { "type": "string", "enum": APPS }
                },
                "required": ["action"]
            }),
        });
        specs.push(ToolSpec {
            name: "system".into(),
            description: "Diagnose or repair the whole operating system, not only OpenClaw. `check` reports \
                failed services, core services (gateway, nginx, TLS, network, DNS), nginx config, certificate, \
                disk and inode use, memory, time sync, interrupted package installs, apps that should be running, \
                and file permissions, one line each (ok, warn, fail). `repair` fixes what it can (finishes \
                package installs, frees disk, restores permissions, renews the certificate, restarts failed \
                services and apps) and checks again. Run `check` first and explain the result to the user.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["check", "repair"] }
                },
                "required": ["action"]
            }),
        });
    }
    for app in &API_APPS {
        if access_file(ctx, app.tool).is_file() {
            specs.push(ToolSpec {
                name: app.tool.into(),
                description: app.description.into(),
                input_schema: request_schema(app),
            });
        }
    }
    specs
}

fn request_schema(app: &ApiApp) -> Value {
    let mut properties = json!({
        "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"] },
        "path": { "type": "string", "description": format!("Starts with one of: {}", app.prefixes.join(", ")) },
        "query": { "type": "object", "description": "Query string parameters", "additionalProperties": { "type": ["string", "number", "boolean"] } },
        "body": { "description": "JSON request body" }
    });
    if !app.headers.is_empty() {
        properties["headers"] = json!({
            "type": "object",
            "description": format!("Optional headers: {}", app.headers.join(", ")),
            "additionalProperties": { "type": "string" }
        });
    }
    json!({ "type": "object", "properties": properties, "required": ["method", "path"] })
}

pub async fn run(name: &str, input: &Value, ctx: &AppsContext) -> Result<String> {
    if name == "apps" {
        return manage(input, ctx).await;
    }
    if name == "system" {
        let (line, timeout) = match input.get("action").and_then(Value::as_str) {
            Some("check") => ("doctor", BROKER_TIMEOUT),
            Some("repair") => ("repair", REPAIR_TIMEOUT),
            Some(other) => bail!("unknown action `{other}` (check, repair)"),
            None => bail!("missing string argument `action`"),
        };
        let (body, code) = broker_exchange(line, timeout, ctx).await?;
        // Exit 1 is a result (the lines say what is wrong); anything else means the doctor itself failed.
        return match code {
            0 => Ok(clip(&body)),
            1 => Ok(format!("{}\n(exit 1: some checks failed)", clip(&body))),
            _ => bail!("`{line}` did not run (exit {code}):\n{}", clip(&body)),
        };
    }
    let app = api_app(name).with_context(|| format!("unknown tool `{name}`"))?;
    request(app, input, ctx).await
}

fn clip(text: &str) -> String {
    if text.len() <= MAX_OUTPUT {
        return text.to_string();
    }
    let mut end = MAX_OUTPUT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n[... {} more bytes]", &text[..end], text.len() - end)
}

/// The broker line for a manage request, validated here as well as by the broker.
fn broker_line(input: &Value) -> Result<(String, Duration)> {
    let action = input
        .get("action")
        .and_then(Value::as_str)
        .context("missing string argument `action`")?;
    let app = input.get("app").and_then(Value::as_str);
    if let Some(app) = app
        && !APPS.contains(&app)
    {
        bail!("unknown app `{app}` (known: {})", APPS.join(", "));
    }
    match (action, app) {
        ("list", _) => Ok(("list".to_string(), BROKER_TIMEOUT)),
        ("enable", Some(app)) => Ok((format!("enable {app}"), ENABLE_TIMEOUT)),
        ("status" | "disable", Some(app)) => Ok((format!("{action} {app}"), BROKER_TIMEOUT)),
        ("status" | "enable" | "disable", None) => bail!("`{action}` needs `app`"),
        (other, _) => bail!("unknown action `{other}` (list, status, enable, disable)"),
    }
}

async fn manage(input: &Value, ctx: &AppsContext) -> Result<String> {
    let (line, timeout) = broker_line(input)?;
    let (body, code) = broker_exchange(&line, timeout, ctx).await?;
    if code != 0 {
        bail!("`{line}` failed (exit {code}):\n{}", clip(&body));
    }
    Ok(clip(&body))
}

/// The system diagnosis through the broker: its lines and exit code (1 when a check failed).
pub async fn system_check(ctx: &AppsContext) -> Result<(String, i32)> {
    broker_exchange("doctor", BROKER_TIMEOUT, ctx).await
}

/// The system repair through the broker (the broker runs it as root).
pub async fn system_repair(ctx: &AppsContext) -> Result<(String, i32)> {
    broker_exchange("repair", REPAIR_TIMEOUT, ctx).await
}

/// One line to the broker; its output and the exit code of the command it ran.
async fn broker_exchange(
    line: &str,
    timeout: Duration,
    ctx: &AppsContext,
) -> Result<(String, i32)> {
    let exchange = async {
        let mut stream = tokio::net::UnixStream::connect(&ctx.broker_socket)
            .await
            .with_context(|| {
                format!(
                    "cannot reach the apps broker at {}",
                    ctx.broker_socket.display()
                )
            })?;
        stream.write_all(format!("{line}\n").as_bytes()).await?;
        stream.shutdown().await?;
        let mut output = Vec::new();
        stream.read_to_end(&mut output).await?;
        anyhow::Ok(output)
    };
    let output = tokio::time::timeout(timeout, exchange)
        .await
        .with_context(|| format!("`{line}` did not finish within {}s", timeout.as_secs()))??;
    let text = String::from_utf8_lossy(&output);
    let (body, code) = match text.trim_end().rsplit_once('\n') {
        Some((body, last)) if last.starts_with(EXIT_MARKER) => (body, &last[EXIT_MARKER.len()..]),
        None if text.trim_end().starts_with(EXIT_MARKER) => {
            ("", &text.trim_end()[EXIT_MARKER.len()..])
        }
        _ => bail!("the apps broker ended without a result:\n{}", clip(&text)),
    };
    let code: i32 = code
        .trim()
        .parse()
        .with_context(|| format!("the apps broker sent a bad exit code `{}`", code.trim()))?;
    Ok((body.to_string(), code))
}

/// A path the app's tool may call: one of its prefixes, no traversal, no query or fragment, printable ASCII.
fn checked_path<'a>(app: &ApiApp, path: &'a str) -> Result<&'a str> {
    let printable = path.bytes().all(|b| b.is_ascii_graphic());
    let clean = !path.contains("..")
        && !path.contains("//")
        && !path.contains('\\')
        && !path.contains('?')
        && !path.contains('#')
        && !path.contains('%');
    if !printable || !clean || !app.prefixes.iter().any(|prefix| path.starts_with(prefix)) {
        bail!(
            "path `{path}` is not allowed for {}: it must start with one of {} and contain no `..`, `//`, `?`, `#`, `%` or spaces \
             (put parameters in `query`)",
            app.tool,
            app.prefixes.join(", ")
        );
    }
    Ok(path)
}

fn query_pairs(input: &Value) -> Result<Vec<(String, String)>> {
    let Some(query) = input.get("query") else {
        return Ok(Vec::new());
    };
    let object = query.as_object().context("`query` must be an object")?;
    object
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => bail!("query parameter `{key}` must be a string, number or boolean"),
            };
            Ok((key.clone(), value))
        })
        .collect()
}

fn extra_headers(app: &ApiApp, input: &Value) -> Result<Vec<(String, String)>> {
    let Some(headers) = input.get("headers") else {
        return Ok(Vec::new());
    };
    let object: &Map<String, Value> = headers.as_object().context("`headers` must be an object")?;
    object
        .iter()
        .map(|(name, value)| {
            let lower = name.to_ascii_lowercase();
            if !app.headers.contains(&lower.as_str()) {
                bail!(
                    "header `{name}` is not allowed for {} (allowed: {})",
                    app.tool,
                    if app.headers.is_empty() {
                        "none".to_string()
                    } else {
                        app.headers.join(", ")
                    }
                );
            }
            let value = value
                .as_str()
                .with_context(|| format!("header `{name}` must be a string"))?;
            Ok((lower, value.to_string()))
        })
        .collect()
}

fn load_access(ctx: &AppsContext, app: &ApiApp) -> Result<Access> {
    let path = access_file(ctx, app.tool);
    let raw = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "{} is not enabled for OpenClaw (no {}); use the `apps` tool to enable it",
            app.tool,
            path.display()
        )
    })?;
    let access: Access = serde_json::from_str(&raw)
        .with_context(|| format!("{} is not valid access data", path.display()))?;
    // Only the app's loopback address: a damaged or altered file cannot send the credentials elsewhere.
    let rest = access
        .base_url
        .strip_prefix("http://127.0.0.1:")
        .with_context(|| {
            format!(
                "{}: baseUrl must be http://127.0.0.1:<port>",
                path.display()
            )
        })?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        bail!(
            "{}: baseUrl must be http://127.0.0.1:<port>",
            path.display()
        );
    }
    Ok(access)
}

async fn request(app: &ApiApp, input: &Value, ctx: &AppsContext) -> Result<String> {
    let method = input
        .get("method")
        .and_then(Value::as_str)
        .context("missing string argument `method`")?;
    let method = match method {
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" => {
            reqwest::Method::from_bytes(method.as_bytes()).expect("valid method")
        }
        other => bail!("unsupported method `{other}`"),
    };
    let path = checked_path(
        app,
        input
            .get("path")
            .and_then(Value::as_str)
            .context("missing string argument `path`")?,
    )?;
    let query = query_pairs(input)?;
    let headers = extra_headers(app, input)?;
    let access = load_access(ctx, app)?;

    // Loopback only, so no proxy, and no redirects that could carry the credentials away.
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()?;
    let mut url = reqwest::Url::parse(&format!("{}{}", access.base_url, path))
        .context("invalid request URL")?;
    if !query.is_empty() {
        url.query_pairs_mut()
            .extend_pairs(query.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    let mut builder = client
        .request(method, url)
        .header("accept", "application/json");
    for (name, value) in &access.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    for (name, value) in &headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    if let Some(body) = input.get("body") {
        builder = builder.json(body);
    }
    let response = builder.send().await.with_context(|| {
        format!(
            "{} did not answer (is it running? see the `apps` tool)",
            app.tool
        )
    })?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    let result = format!("HTTP {}\n{}", status.as_u16(), clip(&text));
    if status.is_success() {
        Ok(result)
    } else {
        bail!(result)
    }
}

/// For `openclaw doctor`: which apps OpenClaw can use right now.
pub fn summary(ctx: &AppsContext) -> String {
    let granted: Vec<&str> = API_APPS
        .iter()
        .filter(|app| access_file(ctx, app.tool).is_file())
        .map(|app| app.tool)
        .collect();
    format!(
        "broker {}; access: {}",
        if ctx.broker_socket.exists() {
            "available"
        } else {
            "absent"
        },
        if granted.is_empty() {
            "none".to_string()
        } else {
            granted.join(", ")
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn ctx(dir: &Path) -> AppsContext {
        AppsContext {
            access_dir: dir.join("access"),
            broker_socket: dir.join("broker.sock"),
        }
    }

    #[test]
    fn tools_appear_only_when_available() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        assert!(specs(&ctx).is_empty());
        std::fs::create_dir_all(&ctx.access_dir).unwrap();
        std::fs::write(
            ctx.access_dir.join("supabase.json"),
            r#"{"baseUrl":"http://127.0.0.1:18000"}"#,
        )
        .unwrap();
        let names: Vec<_> = specs(&ctx).iter().map(|s| s.name.to_string()).collect();
        assert_eq!(names, ["supabase"]);
    }

    #[test]
    fn paths_stay_inside_the_app_api() {
        let supabase = api_app("supabase").unwrap();
        assert!(checked_path(supabase, "/rest/v1/notes").is_ok());
        assert!(checked_path(supabase, "/pg/query").is_ok());
        for bad in [
            "/",
            "/rest/v2/x",
            "/rest/v1/../pg",
            "/rest/v1//x",
            "/rest/v1/x?select=*",
            "/rest/v1/%2e%2e/x",
            "/rest/v1/a b",
            "http://evil/rest/v1/",
        ] {
            assert!(checked_path(supabase, bad).is_err(), "{bad}");
        }
        let ninja = api_app("invoiceninja").unwrap();
        assert!(checked_path(ninja, "/api/v1/clients").is_ok());
        assert!(checked_path(ninja, "/rest/v1/x").is_err());
    }

    #[test]
    fn only_listed_headers_pass() {
        let supabase = api_app("supabase").unwrap();
        assert!(
            extra_headers(
                supabase,
                &json!({"headers": {"Prefer": "return=representation"}})
            )
            .is_ok()
        );
        assert!(extra_headers(supabase, &json!({"headers": {"apikey": "x"}})).is_err());
        assert!(extra_headers(supabase, &json!({"headers": {"Authorization": "x"}})).is_err());
        let ninja = api_app("invoiceninja").unwrap();
        assert!(extra_headers(ninja, &json!({"headers": {"X-API-TOKEN": "x"}})).is_err());
    }

    #[test]
    fn access_must_point_at_loopback() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        std::fs::create_dir_all(&ctx.access_dir).unwrap();
        let ninja = api_app("invoiceninja").unwrap();
        for bad in [
            r#"{"baseUrl":"http://10.0.0.5:8080"}"#,
            r#"{"baseUrl":"http://127.0.0.1:18080@evil.example"}"#,
            r#"{"baseUrl":"https://127.0.0.1:8080"}"#,
            r#"{"baseUrl":"http://127.0.0.1:"}"#,
        ] {
            std::fs::write(ctx.access_dir.join("invoiceninja.json"), bad).unwrap();
            assert!(load_access(&ctx, ninja).is_err(), "{bad}");
        }
        std::fs::write(
            ctx.access_dir.join("invoiceninja.json"),
            r#"{"baseUrl":"http://127.0.0.1:18080","headers":{"X-API-TOKEN":"t"}}"#,
        )
        .unwrap();
        assert!(load_access(&ctx, ninja).is_ok());
    }

    #[test]
    fn broker_lines_are_a_closed_set() {
        assert_eq!(broker_line(&json!({"action": "list"})).unwrap().0, "list");
        assert_eq!(
            broker_line(&json!({"action": "enable", "app": "supabase"}))
                .unwrap()
                .0,
            "enable supabase"
        );
        assert!(broker_line(&json!({"action": "purge", "app": "supabase"})).is_err());
        assert!(broker_line(&json!({"action": "credentials", "app": "supabase"})).is_err());
        assert!(broker_line(&json!({"action": "enable"})).is_err());
        assert!(broker_line(&json!({"action": "enable", "app": "supabase; reboot"})).is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn manage_reads_the_broker_result() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let listener = tokio::net::UnixListener::bind(&ctx.broker_socket).unwrap();
        let server = tokio::spawn(async move {
            for reply in [
                "APP ...\nopenclaw-apps-exit: 0\n",
                "no such app\nopenclaw-apps-exit: 1\n",
                "cut",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut line = Vec::new();
                stream.read_to_end(&mut line).await.unwrap();
                assert!(line.ends_with(b"\n"));
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        assert_eq!(
            manage(&json!({"action": "list"}), &ctx).await.unwrap(),
            "APP ..."
        );
        let failed = manage(&json!({"action": "status", "app": "univer"}), &ctx)
            .await
            .unwrap_err()
            .to_string();
        assert!(failed.contains("exit 1") && failed.contains("no such app"));
        assert!(manage(&json!({"action": "list"}), &ctx).await.is_err());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn system_tool_sends_doctor_and_repair() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let listener = tokio::net::UnixListener::bind(&ctx.broker_socket).unwrap();
        let names: Vec<_> = specs(&ctx).iter().map(|s| s.name.to_string()).collect();
        assert_eq!(names, ["apps", "system"]);
        let server = tokio::spawn(async move {
            let mut lines = Vec::new();
            for reply in [
                "fail disk /: 97% used\nopenclaw-apps-exit: 1\n",
                "fixed disk: journal vacuumed\nopenclaw-apps-exit: 0\n",
            ] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut line = Vec::new();
                stream.read_to_end(&mut line).await.unwrap();
                lines.push(String::from_utf8(line).unwrap());
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
            lines
        });
        let check = run("system", &json!({"action": "check"}), &ctx)
            .await
            .unwrap();
        assert!(check.contains("97% used") && check.contains("exit 1"));
        let repair = run("system", &json!({"action": "repair"}), &ctx)
            .await
            .unwrap();
        assert_eq!(repair, "fixed disk: journal vacuumed");
        assert!(run("system", &json!({"action": "rm"}), &ctx).await.is_err());
        assert_eq!(server.await.unwrap(), ["doctor\n", "repair\n"]);
    }
}
