//! Configuration owner: locates the state directory, reads the JSON5 config file,
//! loads `.env` secrets without overriding the process environment, and resolves
//! provider credentials.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_MODEL: &str = "anthropic/claude-sonnet-5-5";
pub const DEFAULT_PORT: u16 = 18789;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
    pub agent: AgentConfig,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub gateway: GatewayConfig,
    pub tools: ToolsConfig,
    pub mcp: McpConfig,
    pub telegram: TelegramConfig,
}

/// MCP servers the agent can use (see `crate::mcp`).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpConfig {
    /// Name (lowercase letters, digits and dashes) → how to start the server.
    pub servers: BTreeMap<String, McpServerConfig>,
}

/// One MCP server, started as a local command that speaks MCP on its standard input and output.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct McpServerConfig {
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    /// Plain settings for the server. Secrets do not go here: name them in `envFrom`.
    pub env: BTreeMap<String, String>,
    /// Variables passed from the agent's environment (the private `.env`), e.g. an API key.
    pub env_from: Vec<String>,
    /// Working directory; defaults to the workspace. It is writable for the server.
    pub cwd: Option<PathBuf>,
    /// Extra locations the server may read (inside the Landlock confinement).
    pub read_paths: Vec<PathBuf>,
    /// Extra locations the server may read and write.
    pub write_paths: Vec<PathBuf>,
    /// Confine the server like `exec` (Linux Landlock). On by default.
    pub sandbox: bool,
    /// Seconds a start or a tool call may take.
    pub timeout_secs: u64,
    /// File creation mask for the server, in octal (e.g. "007" to share a folder with a group).
    /// Unset: inherited (the Gateway's 077). It must keep files closed to others.
    pub umask: Option<String>,
    /// The server's own tool names that run without asking (read-only tools); every other call
    /// waits for the user's approval, as `exec` does.
    pub trusted_tools: Vec<String>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            command: String::new(),
            args: Vec::new(),
            env: BTreeMap::new(),
            env_from: Vec::new(),
            cwd: None,
            read_paths: Vec::new(),
            write_paths: Vec::new(),
            sandbox: true,
            timeout_secs: 120,
            umask: None,
            trusted_tools: Vec::new(),
        }
    }
}

/// The Telegram bot channel (see `crate::telegram`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TelegramConfig {
    /// Environment variable (in the private `.env`) holding the bot token from @BotFather.
    pub token_env: String,
    /// Chats allowed to use the agent. Messages from any other chat get only their chat id back,
    /// so the owner can add it here.
    pub allowed_chat_ids: Vec<i64>,
    /// Bot API address (tests point it at a local server).
    pub api_base: String,
    /// Seconds an approval request waits for a button press before it counts as declined.
    pub approval_timeout_secs: u64,
}

impl Default for TelegramConfig {
    fn default() -> Self {
        Self {
            token_env: "TELEGRAM_BOT_TOKEN".to_string(),
            allowed_chat_ids: Vec::new(),
            api_base: "https://api.telegram.org".to_string(),
            approval_timeout_secs: 600,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AgentConfig {
    /// `provider/model`, e.g. `anthropic/claude-sonnet-5-5` or `ollama/llama3.3`.
    pub model: String,
    /// Models tried in order when the primary one cannot answer (unreachable, rate limited,
    /// overloaded, key missing or rejected), e.g. `["ollama/qwen3.8:27b"]` for a local model.
    pub fallbacks: Vec<String>,
    pub system_prompt: Option<String>,
    /// Working directory for tools. Defaults to `<state>/workspace`.
    pub workspace: Option<PathBuf>,
    pub max_turns: u32,
    pub max_tokens: u32,
    /// Agent runs that may call the model at the same time (all sessions together).
    pub max_concurrent_runs: usize,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: DEFAULT_MODEL.to_string(),
            fallbacks: Vec::new(),
            system_prompt: None,
            workspace: None,
            max_turns: 24,
            max_tokens: 8192,
            max_concurrent_runs: 4,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Anthropic,
    Openai,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    pub base_url: Option<String>,
    /// Name of the environment variable holding the key. Keys never live in the config file.
    pub api_key_env: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayConfig {
    pub bind: String,
    pub port: u16,
    pub auth: GatewayAuth,
    pub http: GatewayHttp,
    /// Allow a non-loopback bind. The Gateway speaks plain HTTP/WebSocket, so the token would cross
    /// the network unencrypted: put a TLS front (nginx, as the ISO does) before it instead.
    pub allow_plaintext_lan: bool,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1".to_string(),
            port: DEFAULT_PORT,
            auth: GatewayAuth::default(),
            http: GatewayHttp::default(),
            allow_plaintext_lan: false,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayAuth {
    pub mode: AuthMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AuthMode {
    #[default]
    Token,
    None,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayHttp {
    pub chat_completions: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolsConfig {
    /// Tool names the agent may not call.
    pub deny: Vec<String>,
    pub exec_timeout_secs: u64,
    /// Keep file tools inside the workspace.
    pub confine_to_workspace: bool,
    /// Where `openclaw-apps` puts the per-app access files (system apps).
    pub apps_access_dir: PathBuf,
    /// Unix socket of the root apps broker.
    pub apps_broker_socket: PathBuf,
    /// Run `exec` commands confined by Landlock (Linux): workspace and temporary directories
    /// writable, system directories read-only, the rest unreachable.
    pub sandbox_exec: bool,
    /// Tools whose every call needs the user's approval (besides the built-in rules for
    /// `exec`, app management and system repair; see `crate::approval`).
    pub require_approval: Vec<String>,
    /// Built-in approval rules off (`exec`, app enable/disable, system repair run without asking).
    pub auto_approve: bool,
}

impl Default for ToolsConfig {
    fn default() -> Self {
        Self {
            deny: Vec::new(),
            exec_timeout_secs: 120,
            confine_to_workspace: true,
            apps_access_dir: PathBuf::from(crate::apps::DEFAULT_ACCESS_DIR),
            apps_broker_socket: PathBuf::from(crate::apps::DEFAULT_BROKER_SOCKET),
            sandbox_exec: true,
            require_approval: Vec::new(),
            auto_approve: false,
        }
    }
}

/// Resolved filesystem layout for one OpenClaw install.
#[derive(Clone, Debug)]
pub struct Paths {
    pub state_dir: PathBuf,
    pub config_file: PathBuf,
    pub database: PathBuf,
    pub env_file: PathBuf,
    pub gateway_token_file: PathBuf,
}

impl Paths {
    pub fn resolve() -> Result<Self> {
        let state_dir = match std::env::var_os("OPENCLAW_STATE_DIR") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => home_dir()
                .context("cannot find the home directory; set OPENCLAW_STATE_DIR")?
                .join(".openclaw"),
        };
        Ok(Self::from_state_dir(state_dir))
    }

    pub fn from_state_dir(state_dir: PathBuf) -> Self {
        let config_file = match std::env::var_os("OPENCLAW_CONFIG_PATH") {
            Some(path) if !path.is_empty() => PathBuf::from(path),
            _ => state_dir.join("openclaw.json"),
        };
        Self {
            database: state_dir.join("openclaw-rs.sqlite"),
            env_file: state_dir.join(".env"),
            gateway_token_file: state_dir.join("gateway.token"),
            config_file,
            state_dir,
        }
    }

    pub fn ensure_state_dir(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("cannot create {}", self.state_dir.display()))?;
        restrict_permissions(&self.state_dir, 0o700)
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(unix)]
pub fn restrict_permissions(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("cannot set permissions on {}", path.display()))
}

#[cfg(not(unix))]
pub fn restrict_permissions(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

impl Config {
    /// Read the config file; a missing file yields defaults.
    pub fn load(paths: &Paths) -> Result<Self> {
        match std::fs::read_to_string(&paths.config_file) {
            Ok(text) if text.trim().is_empty() => Ok(Self::default()),
            Ok(text) => json5::from_str(&text)
                .with_context(|| format!("invalid config in {}", paths.config_file.display())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => {
                Err(error).with_context(|| format!("cannot read {}", paths.config_file.display()))
            }
        }
    }

    pub fn workspace(&self, paths: &Paths) -> PathBuf {
        self.agent
            .workspace
            .clone()
            .unwrap_or_else(|| paths.state_dir.join("workspace"))
    }

    /// Resolve a `provider/model` reference to its provider settings.
    pub fn resolve_model(&self, model_ref: &str) -> Result<ResolvedModel> {
        let Some((provider, model)) = model_ref.split_once('/') else {
            bail!("model `{model_ref}` must look like `provider/model`, e.g. `{DEFAULT_MODEL}`");
        };
        if provider.is_empty() || model.is_empty() {
            bail!("model `{model_ref}` must look like `provider/model`");
        }
        let settings = match self.providers.get(provider) {
            Some(settings) => settings.clone(),
            None => builtin_provider(provider).with_context(|| {
                format!(
                    "unknown provider `{provider}`; add it under `providers` in the config \
                     (kind `anthropic` or `openai`) with a baseUrl"
                )
            })?,
        };
        let base_url = settings
            .base_url
            .clone()
            .or_else(|| builtin_provider(provider).and_then(|p| p.base_url))
            .with_context(|| format!("provider `{provider}` needs a baseUrl"))?;
        let key_env = settings
            .api_key_env
            .clone()
            .or_else(|| builtin_provider(provider).and_then(|p| p.api_key_env));
        let api_key = key_env
            .as_deref()
            .and_then(|name| std::env::var(name).ok())
            .filter(|value| !value.trim().is_empty());
        Ok(ResolvedModel {
            provider: provider.to_string(),
            model: model.to_string(),
            kind: settings.kind,
            base_url: base_url.trim_end_matches('/').to_string(),
            api_key_env: key_env,
            api_key,
        })
    }
}

fn builtin_provider(name: &str) -> Option<ProviderConfig> {
    let (kind, base, key) = match name {
        "anthropic" => (
            ProviderKind::Anthropic,
            "https://api.anthropic.com",
            Some("ANTHROPIC_API_KEY"),
        ),
        "openai" => (
            ProviderKind::Openai,
            "https://api.openai.com/v1",
            Some("OPENAI_API_KEY"),
        ),
        "openrouter" => (
            ProviderKind::Openai,
            "https://openrouter.ai/api/v1",
            Some("OPENROUTER_API_KEY"),
        ),
        "groq" => (
            ProviderKind::Openai,
            "https://api.groq.com/openai/v1",
            Some("GROQ_API_KEY"),
        ),
        "deepseek" => (
            ProviderKind::Openai,
            "https://api.deepseek.com/v1",
            Some("DEEPSEEK_API_KEY"),
        ),
        "mistral" => (
            ProviderKind::Openai,
            "https://api.mistral.ai/v1",
            Some("MISTRAL_API_KEY"),
        ),
        "ollama" => (ProviderKind::Openai, "http://127.0.0.1:11434/v1", None),
        "lmstudio" => (ProviderKind::Openai, "http://127.0.0.1:1234/v1", None),
        _ => return None,
    };
    Some(ProviderConfig {
        kind,
        base_url: Some(base.to_string()),
        api_key_env: key.map(str::to_string),
    })
}

/// Model reference resolved against config and environment. `Debug` hides the key.
#[derive(Clone)]
pub struct ResolvedModel {
    pub provider: String,
    pub model: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
}

impl std::fmt::Debug for ResolvedModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedModel")
            .field("provider", &self.provider)
            .field("model", &self.model)
            .field("kind", &self.kind)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<set>"))
            .finish()
    }
}

/// Load `KEY=value` lines from the state `.env` into the process environment.
/// Variables already set win, so the shell can always override the file.
pub fn load_env_file(path: &Path) -> Result<usize> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut loaded = 0;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or(value);
        if std::env::var_os(key).is_none() {
            // SAFETY: called once during single-threaded startup, before any runtime threads exist.
            unsafe { std::env::set_var(key, value) };
            loaded += 1;
        }
    }
    Ok(loaded)
}

/// Shortest Gateway token accepted from the environment (generated tokens are longer).
pub const MIN_TOKEN_LEN: usize = 32;

/// Return the Gateway shared token: `OPENCLAW_GATEWAY_TOKEN`, else the token file,
/// else a freshly generated token persisted with mode 0600.
///
/// Concurrent first callers (the service and `openclaw gateway token`) agree on one token:
/// each writes a complete private temp file and publishes it with a hard link, which fails
/// if the token file already exists; the loser reads the winner's token.
pub fn gateway_token(paths: &Paths) -> Result<String> {
    if let Ok(token) = std::env::var("OPENCLAW_GATEWAY_TOKEN")
        && !token.trim().is_empty()
    {
        let token = token.trim();
        if token.len() < MIN_TOKEN_LEN {
            bail!(
                "OPENCLAW_GATEWAY_TOKEN must be at least {MIN_TOKEN_LEN} characters; \
                 unset it to use the generated token"
            );
        }
        return Ok(token.to_string());
    }
    if let Some(token) = read_token_file(&paths.gateway_token_file)? {
        return Ok(token);
    }
    paths.ensure_state_dir()?;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let staged = paths
        .state_dir
        .join(format!(".gateway.token.{}", uuid::Uuid::new_v4().simple()));
    write_private(&staged, &token)?;
    let published = std::fs::hard_link(&staged, &paths.gateway_token_file);
    let _ = std::fs::remove_file(&staged);
    match published {
        Ok(()) => Ok(token),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            match read_token_file(&paths.gateway_token_file)? {
                Some(existing) => Ok(existing),
                // An empty file left by hand: replace it rather than fail forever.
                None => {
                    write_private(&paths.gateway_token_file, &token)?;
                    Ok(token)
                }
            }
        }
        Err(error) => Err(error).context("cannot publish the gateway token file"),
    }
}

fn read_token_file(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(token) if !token.trim().is_empty() => Ok(Some(token.trim().to_string())),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).context("cannot read the gateway token file"),
    }
}

/// Write a file readable only by the owner.
pub fn write_private(path: &Path, contents: &str) -> Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("cannot write {}", path.display()))?;
        file.write_all(contents.as_bytes())?;
        // On disk before anyone can see the name: a power cut must not leave an empty secret file.
        file.sync_all()
            .with_context(|| format!("cannot flush {}", path.display()))?;
        restrict_permissions(path, 0o600)
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, contents).with_context(|| format!("cannot write {}", path.display()))
    }
}

/// Starter config written by `openclaw config init`.
pub const STARTER_CONFIG: &str = r#"// OpenClaw (Rust) configuration. JSON5: comments and trailing commas are allowed.
// API keys never go here: put them in ~/.openclaw/.env (mode 600) or the shell environment.
{
  agent: {
    model: "anthropic/claude-sonnet-5-5",
    // Tried in order when the model above cannot answer, e.g. a local model:
    // fallbacks: ["ollama/qwen3.8:27b"],
    maxTurns: 24,
    maxTokens: 8192,
    // workspace: "/home/me/work",
  },
  providers: {
    // Any OpenAI-compatible server:
    // local: { kind: "openai", baseUrl: "http://127.0.0.1:8000/v1", apiKeyEnv: "LOCAL_API_KEY" },
  },
  gateway: {
    bind: "127.0.0.1",
    port: 18789,
    auth: { mode: "token" },
    http: { chatCompletions: false },
  },
  tools: {
    deny: [],
    execTimeoutSecs: 120,
    confineToWorkspace: true,
  },
  // MCP servers: their tools appear to the agent as mcp__<server>__<tool>. Every call waits for
  // your approval (as exec does) unless the tool is in trustedTools; servers run confined.
  mcp: {
    servers: {
      // reaper: {
      //   command: "python3",
      //   args: ["/home/me/reaper-daemon/reaper_mcp.py"],
      //   readPaths: ["/home/me/reaper-daemon"],
      //   writePaths: ["/home/me/reaper-daemon/inbox", "/home/me/reaper-daemon/outbox"],
      //   trustedTools: ["get_status", "get_context"],
      // },
    },
  },
  // Telegram bot (`openclaw telegram`): token in .env as TELEGRAM_BOT_TOKEN.
  telegram: {
    allowedChatIds: [],
  },
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_config_parses_and_matches_defaults() {
        let config: Config = json5::from_str(STARTER_CONFIG).unwrap();
        assert_eq!(config.agent.model, DEFAULT_MODEL);
        assert_eq!(config.gateway.port, DEFAULT_PORT);
        assert_eq!(config.gateway.auth.mode, AuthMode::Token);
        assert!(config.tools.confine_to_workspace);
    }

    #[test]
    fn resolves_builtin_and_custom_providers() {
        let mut config = Config::default();
        let anthropic = config.resolve_model("anthropic/claude-x").unwrap();
        assert_eq!(anthropic.kind, ProviderKind::Anthropic);
        assert_eq!(anthropic.base_url, "https://api.anthropic.com");
        config.providers.insert(
            "local".into(),
            ProviderConfig {
                kind: ProviderKind::Openai,
                base_url: Some("http://127.0.0.1:9/v1/".into()),
                api_key_env: None,
            },
        );
        let local = config.resolve_model("local/m/with/slash").unwrap();
        assert_eq!(local.model, "m/with/slash");
        assert_eq!(local.base_url, "http://127.0.0.1:9/v1");
        assert!(config.resolve_model("nobody/x").is_err());
        assert!(config.resolve_model("no-slash").is_err());
    }

    #[test]
    fn debug_never_prints_the_key() {
        let resolved = ResolvedModel {
            provider: "p".into(),
            model: "m".into(),
            kind: ProviderKind::Openai,
            base_url: "u".into(),
            api_key_env: None,
            api_key: Some("sk-secret-value".into()),
        };
        assert!(!format!("{resolved:?}").contains("sk-secret"));
    }

    #[test]
    fn concurrent_first_calls_share_one_token() {
        let dir = std::env::temp_dir().join(format!("openclaw-token-{}", uuid::Uuid::new_v4()));
        let paths = Paths::from_state_dir(dir.clone());
        let tokens: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..16)
                .map(|_| scope.spawn(|| gateway_token(&paths).unwrap()))
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let on_disk = std::fs::read_to_string(&paths.gateway_token_file).unwrap();
        assert!(tokens.iter().all(|t| t == on_disk.trim()));
        assert_eq!(on_disk.len(), 64);
        let leftovers = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1, "staged temp files must be removed");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
