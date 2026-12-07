//! Built-in agent tools: `read`, `write`, `edit`, `ls`, and `exec`, plus the system app tools
//! (`apps`, `supabase`, `invoiceninja`, `engram`; see `crate::apps`) and internet access
//! (`web_fetch`, `web_search`; see `crate::web`).
//! File tools resolve paths against the workspace and, when confinement is on,
//! refuse any path whose real location escapes it (symlinks included).

use crate::apps::{self, AppsContext};
use crate::message::ToolSpec;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;

const MAX_READ_BYTES: u64 = 256 * 1024;
/// Largest file `edit` rewrites.
const MAX_EDIT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_EXEC_OUTPUT: usize = 64 * 1024;
const MAX_EXEC_TIMEOUT_SECS: u64 = 3600;

#[derive(Clone, Debug)]
pub struct ToolContext {
    pub workspace: PathBuf,
    pub confine: bool,
    pub exec_timeout: Duration,
    pub deny: Vec<String>,
    pub apps: AppsContext,
    /// The `openclaw` binary that confines `exec` commands (`crate::sandbox`); `None` runs them
    /// unconfined (still with a clean environment).
    pub sandbox: Option<PathBuf>,
}

impl ToolContext {
    pub fn from_config(config: &crate::config::Config, workspace: PathBuf) -> Self {
        Self {
            workspace,
            confine: config.tools.confine_to_workspace,
            exec_timeout: Duration::from_secs(config.tools.exec_timeout_secs.max(1)),
            deny: config.tools.deny.clone(),
            apps: AppsContext::from_config(&config.tools),
            sandbox: if config.tools.sandbox_exec {
                std::env::current_exe().ok()
            } else {
                None
            },
        }
    }
}

/// Tools offered to the model: the built-ins plus the app tools available right now, minus `deny`.
pub fn specs(ctx: &ToolContext) -> Vec<ToolSpec> {
    all_specs()
        .into_iter()
        .chain(apps::specs(&ctx.apps))
        .chain(crate::web::specs(&ctx.apps.access_dir))
        .filter(|spec| !ctx.deny.iter().any(|name| *name == spec.name))
        .collect()
}

fn all_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read".into(),
            description: "Read a UTF-8 text file. Returns numbered lines. Paths are relative to the workspace.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 1, "description": "First line, 1-based" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Maximum lines" }
                },
                "required": ["path"]
            }),
        },
        ToolSpec {
            name: "write".into(),
            description: "Create or overwrite a file with the given content, creating parent directories.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" }, "content": { "type": "string" } },
                "required": ["path", "content"]
            }),
        },
        ToolSpec {
            name: "edit".into(),
            description: "Replace one exact, unique occurrence of old_text with new_text in a file.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_text": { "type": "string" },
                    "new_text": { "type": "string" }
                },
                "required": ["path", "old_text", "new_text"]
            }),
        },
        ToolSpec {
            name: "ls".into(),
            description: "List a directory (default: the workspace root). Directories end with '/'.".into(),
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }),
        },
        ToolSpec {
            name: "exec".into(),
            description: "Run a shell command in the workspace and return its exit code, stdout and stderr.".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": { "type": "string" },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 3600 }
                },
                "required": ["command"]
            }),
        },
    ]
}

/// Run one tool call. `Err` means the call failed; its text goes back to the model as an error result.
pub async fn run(name: &str, input: &Value, ctx: &ToolContext) -> Result<String> {
    if ctx.deny.iter().any(|denied| denied == name) {
        bail!("tool `{name}` is disabled by tools.deny");
    }
    match name {
        "read" => read(input, ctx).await,
        "write" => write(input, ctx).await,
        "edit" => edit(input, ctx).await,
        "ls" => list(input, ctx).await,
        "exec" => exec(input, ctx).await,
        other if apps::handles(other) => apps::run(other, input, &ctx.apps).await,
        other if crate::web::handles(other) => {
            crate::web::run(other, input, &ctx.apps.access_dir).await
        }
        other => bail!("unknown tool `{other}`"),
    }
}

fn str_arg<'a>(input: &'a Value, key: &str) -> Result<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .with_context(|| format!("missing string argument `{key}`"))
}

/// Lexically normalize `a/b/../c` without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve the real location of `path`, following symlinks through its nearest existing ancestor.
/// A dangling symlink counts as existing, so resolving it fails instead of being treated as a new
/// plain name inside the workspace (writing through it would land on its target).
fn real_location(path: &Path) -> Result<PathBuf> {
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while std::fs::symlink_metadata(&existing).is_err() {
        let Some(name) = existing.file_name() else {
            break;
        };
        rest.push(name.to_os_string());
        if !existing.pop() {
            break;
        }
    }
    let mut real = existing
        .canonicalize()
        .with_context(|| format!("cannot resolve {}", existing.display()))?;
    for name in rest.into_iter().rev() {
        real.push(name);
    }
    Ok(real)
}

pub fn resolve_path(raw: &str, ctx: &ToolContext) -> Result<PathBuf> {
    if raw.trim().is_empty() {
        bail!("path is empty");
    }
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        normalize(candidate)
    } else {
        normalize(&ctx.workspace.join(candidate))
    };
    if ctx.confine {
        let root = ctx
            .workspace
            .canonicalize()
            .with_context(|| format!("workspace {} is missing", ctx.workspace.display()))?;
        let real = real_location(&joined)?;
        if !real.starts_with(&root) {
            bail!("path `{raw}` is outside the workspace (tools.confineToWorkspace is on)");
        }
        return Ok(real);
    }
    Ok(joined)
}

async fn read(input: &Value, ctx: &ToolContext) -> Result<String> {
    let path = resolve_path(str_arg(input, "path")?, ctx)?;
    let meta = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    if meta.is_dir() {
        bail!("{} is a directory; use ls", path.display());
    }
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    let file = tokio::fs::File::open(&path).await?;
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut bytes).await?;
    let text = String::from_utf8(bytes).context("file is not UTF-8 text")?;
    let offset = input
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| n as usize);
    let mut out = String::new();
    for (index, line) in text
        .lines()
        .enumerate()
        .skip(offset - 1)
        .take(limit.unwrap_or(usize::MAX))
    {
        out.push_str(&format!("{:>6}\t{}\n", index + 1, line));
    }
    if meta.len() > MAX_READ_BYTES {
        out.push_str(&format!(
            "[truncated: file is {} bytes, showed the first {MAX_READ_BYTES}]\n",
            meta.len()
        ));
    }
    if out.is_empty() {
        out.push_str("[empty]\n");
    }
    Ok(out)
}

async fn write(input: &Value, ctx: &ToolContext) -> Result<String> {
    let path = resolve_path(str_arg(input, "path")?, ctx)?;
    let content = str_arg(input, "content")?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::write(&path, content)
        .await
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(format!(
        "wrote {} bytes to {}",
        content.len(),
        path.display()
    ))
}

async fn edit(input: &Value, ctx: &ToolContext) -> Result<String> {
    let path = resolve_path(str_arg(input, "path")?, ctx)?;
    let old_text = str_arg(input, "old_text")?;
    let new_text = str_arg(input, "new_text")?;
    if old_text.is_empty() {
        bail!("old_text is empty");
    }
    let meta = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    if !meta.is_file() {
        bail!("{} is not a regular file", path.display());
    }
    if meta.len() > MAX_EDIT_BYTES {
        bail!(
            "{} is {} bytes; edit handles files up to {MAX_EDIT_BYTES}",
            path.display(),
            meta.len()
        );
    }
    let text = tokio::fs::read_to_string(&path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    match text.matches(old_text).count() {
        0 => bail!("old_text was not found in {}", path.display()),
        1 => {}
        n => bail!(
            "old_text occurs {n} times in {}; include more context",
            path.display()
        ),
    }
    tokio::fs::write(&path, text.replacen(old_text, new_text, 1)).await?;
    Ok(format!("edited {}", path.display()))
}

async fn list(input: &Value, ctx: &ToolContext) -> Result<String> {
    let raw = input.get("path").and_then(Value::as_str).unwrap_or(".");
    let path = resolve_path(raw, ctx)?;
    let mut entries = tokio::fs::read_dir(&path)
        .await
        .with_context(|| format!("cannot list {}", path.display()))?;
    let mut names = Vec::new();
    while let Some(entry) = entries.next_entry().await? {
        let mut name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type().await.map(|t| t.is_dir()).unwrap_or(false) {
            name.push('/');
        }
        names.push(name);
    }
    names.sort();
    if names.is_empty() {
        return Ok("[empty directory]".to_string());
    }
    Ok(names.join("\n"))
}

fn clip(bytes: &[u8], dropped: usize) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = if text.len() <= MAX_EXEC_OUTPUT {
        text.into_owned()
    } else {
        let mut cut = MAX_EXEC_OUTPUT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        let extra = text.len() - cut;
        return format!("{}\n[truncated {} bytes]", &text[..cut], extra + dropped);
    };
    if dropped > 0 {
        out.push_str(&format!("\n[truncated {dropped} bytes]"));
    }
    out
}

/// Keep the first `MAX_EXEC_OUTPUT` bytes of a stream and count (but drop) the rest, so a command
/// that prints without end cannot fill memory.
async fn capped(mut stream: impl tokio::io::AsyncRead + Unpin) -> (Vec<u8>, usize) {
    let mut kept = Vec::new();
    let mut dropped = 0;
    let mut buffer = [0u8; 8192];
    loop {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = MAX_EXEC_OUTPUT.saturating_sub(kept.len());
                kept.extend_from_slice(&buffer[..n.min(room)]);
                dropped += n.saturating_sub(room);
            }
        }
    }
    (kept, dropped)
}

/// Kill the command and everything it started (its own process group).
#[cfg(unix)]
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: kill(2) with a negative pid signals that process group; no memory is involved.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
}

async fn exec(input: &Value, ctx: &ToolContext) -> Result<String> {
    let command = str_arg(input, "command")?;
    let timeout = input
        .get("timeout_secs")
        .and_then(Value::as_u64)
        .map(|secs| Duration::from_secs(secs.clamp(1, MAX_EXEC_TIMEOUT_SECS)))
        .unwrap_or(ctx.exec_timeout);
    tokio::fs::create_dir_all(&ctx.workspace).await?;
    let mut cmd = if cfg!(windows) {
        let mut c = tokio::process::Command::new("cmd");
        c.arg("/C").arg(command);
        c
    } else if let Some(launcher) = &ctx.sandbox {
        let mut c = tokio::process::Command::new(launcher);
        c.arg(crate::sandbox::SANDBOX_ARG)
            .arg(&ctx.workspace)
            .arg(command);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    // Only a fixed allowlist of the agent's environment: provider keys and the Gateway token stay out.
    cmd.env_clear();
    if !cfg!(windows) {
        cmd.env("PATH", crate::sandbox::SAFE_PATH)
            .env("HOME", &ctx.workspace)
            .env("TMPDIR", "/tmp")
            .env("TERM", "dumb");
        for name in crate::sandbox::PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
    }
    cmd.current_dir(&ctx.workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().context("cannot start the shell")?;
    let pid = child.id();
    let stdout = child.stdout.take().context("no stdout")?;
    let stderr = child.stderr.take().context("no stderr")?;
    let run = async {
        let (out, err, status) = tokio::join!(capped(stdout), capped(stderr), child.wait());
        (out, err, status)
    };
    let (out, err, status) = match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => {
            #[cfg(unix)]
            kill_group(pid);
            bail!(
                "command timed out after {}s and was killed",
                timeout.as_secs()
            )
        }
    };
    // Background processes left by the command do not outlive the call.
    #[cfg(unix)]
    kill_group(pid);
    let status = status?;
    let code = status
        .code()
        .map(|c| c.to_string())
        .unwrap_or_else(|| "signal".to_string());
    Ok(format!(
        "exit code: {code}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        clip(&out.0, out.1),
        clip(&err.0, err.1)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            workspace: dir.to_path_buf(),
            confine: true,
            exec_timeout: Duration::from_secs(5),
            deny: vec![],
            apps: AppsContext {
                access_dir: dir.join("no-access"),
                broker_socket: dir.join("no-broker.sock"),
            },
            sandbox: None,
        }
    }

    #[tokio::test]
    async fn write_read_edit_ls_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        run(
            "write",
            &json!({"path": "a/b.txt", "content": "hello\nworld\n"}),
            &ctx,
        )
        .await
        .unwrap();
        let read = run("read", &json!({"path": "a/b.txt"}), &ctx)
            .await
            .unwrap();
        assert!(read.contains("1\thello") && read.contains("2\tworld"));
        run(
            "edit",
            &json!({"path": "a/b.txt", "old_text": "world", "new_text": "claw"}),
            &ctx,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a/b.txt")).unwrap(),
            "hello\nclaw\n"
        );
        assert_eq!(run("ls", &json!({}), &ctx).await.unwrap(), "a/");
    }

    #[tokio::test]
    async fn confinement_blocks_escapes_and_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        assert!(
            run("read", &json!({"path": "../../etc/passwd"}), &ctx)
                .await
                .is_err()
        );
        assert!(
            run(
                "write",
                &json!({"path": "/tmp/x-openclaw", "content": "x"}),
                &ctx
            )
            .await
            .is_err()
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", dir.path().join("link")).unwrap();
            assert!(
                run("read", &json!({"path": "link/hostname"}), &ctx)
                    .await
                    .is_err()
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlinks_do_not_escape() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("created-outside");
        let ctx = ctx(dir.path());
        std::os::unix::fs::symlink(&target, dir.path().join("evil")).unwrap();
        assert!(
            run("write", &json!({"path": "evil", "content": "x"}), &ctx)
                .await
                .is_err()
        );
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_hides_secrets_and_caps_output() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        // SAFETY: test-only; no other thread of this test reads this variable.
        unsafe { std::env::set_var("OPENCLAW_TEST_SECRET", "s3cret") };
        let out = run("exec", &json!({"command": "env"}), &ctx).await.unwrap();
        assert!(!out.contains("s3cret") && out.contains("PATH="));
        let out = run(
            "exec",
            &json!({"command": "head -c 1000000 /dev/zero | tr '\\0' a"}),
            &ctx,
        )
        .await
        .unwrap();
        assert!(out.len() < MAX_EXEC_OUTPUT + 1000 && out.contains("[truncated"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_timeout_kills_background_children() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let marker = dir.path().join("late");
        let command = format!("(sleep 2; touch {}) & sleep 10", marker.display());
        let error = run(
            "exec",
            &json!({"command": command, "timeout_secs": 1}),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn edit_requires_a_unique_match() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        std::fs::write(dir.path().join("f"), "x x").unwrap();
        let error = run(
            "edit",
            &json!({"path": "f", "old_text": "x", "new_text": "y"}),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("2 times"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exec_reports_exit_code_and_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ctx(dir.path());
        let out = run("exec", &json!({"command": "echo hi; exit 3"}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 3") && out.contains("hi"));
        let error = run(
            "exec",
            &json!({"command": "sleep 5", "timeout_secs": 1}),
            &ctx,
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
    }

    #[tokio::test]
    async fn denied_tools_are_hidden_and_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut ctx = ctx(dir.path());
        ctx.deny = vec!["exec".into()];
        assert!(specs(&ctx).iter().all(|s| s.name != "exec"));
        assert!(
            run("exec", &json!({"command": "true"}), &ctx)
                .await
                .is_err()
        );
    }
}
