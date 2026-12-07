use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use openclaw::agent::{Agent, AgentEvent};
use openclaw::approval::{ApprovalRequest, Approver};
use openclaw::config::{self, AuthMode, Config, Paths};
use openclaw::gateway;
use openclaw::store::Store;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::mpsc;

#[derive(Parser)]
#[command(
    name = "openclaw",
    version,
    about = "OpenClaw: the AI that actually does things (Rust core)"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run one agent turn and print the reply.
    Agent {
        #[arg(short, long)]
        message: String,
        #[arg(short, long, default_value = "main")]
        session: String,
        /// Override `agent.model` (provider/model).
        #[arg(long)]
        model: Option<String>,
        /// Print the outcome as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Interactive chat on a session (Ctrl-D to quit).
    Chat {
        #[arg(short, long, default_value = "main")]
        session: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Gateway server commands.
    Gateway {
        #[command(subcommand)]
        command: GatewayCommand,
    },
    /// Inspect or reset stored sessions.
    Sessions {
        #[command(subcommand)]
        command: SessionsCommand,
    },
    /// Config file helpers.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Check OpenClaw and the whole system, and explain how to fix problems.
    Doctor {
        /// Repair the system (failed services, disk, permissions, certificate, apps), then check again.
        #[arg(long)]
        fix: bool,
    },
    /// Run the agent as a Telegram bot (token in .env as TELEGRAM_BOT_TOKEN; chats allowed in
    /// telegram.allowedChatIds).
    Telegram,
    /// List or run the agent's tools directly (no model involved).
    Tools {
        #[command(subcommand)]
        command: ToolsCommand,
    },
}

#[derive(Subcommand)]
enum ToolsCommand {
    /// Print the tools the agent can use right now.
    List,
    /// Run one tool and print its result; exits 1 when the tool fails.
    Call {
        name: String,
        /// Tool input as a JSON object.
        #[arg(long, default_value = "{}")]
        input: String,
    },
}

#[derive(Subcommand)]
enum GatewayCommand {
    /// Run the Gateway in the foreground.
    Run {
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        bind: Option<String>,
    },
    /// Print the Gateway shared token (creating it if needed).
    Token,
}

#[derive(Subcommand)]
enum SessionsCommand {
    List,
    History { key: String },
    Reset { key: String },
}

#[derive(Subcommand)]
enum ConfigCommand {
    /// Print the resolved config file path.
    Path,
    /// Print the effective config.
    Show,
    /// Create the state directory, a starter config, and a private `.env`.
    Init,
}

fn main() -> Result<()> {
    // `exec` commands start through this binary, which confines itself and becomes `sh -c`.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(openclaw::sandbox::SANDBOX_ARG) {
        openclaw::sandbox::launcher_main(&args[1..])?;
        return Ok(());
    }
    if args.first().map(String::as_str) == Some(openclaw::sandbox::RUN_ARG) {
        openclaw::sandbox::run_main(&args[1..])?;
        return Ok(());
    }
    let cli = Cli::parse();
    let paths = Paths::resolve()?;
    // Before the runtime starts any threads: load secrets from the private `.env`.
    config::load_env_file(&paths.env_file)?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("OPENCLAW_LOG")
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    let code = runtime.block_on(run(cli, paths))?;
    std::process::exit(code);
}

fn open_agent(paths: &Paths, model: Option<&str>) -> Result<Agent> {
    paths.ensure_state_dir()?;
    let config = Config::load(paths)?;
    let store = Store::open(&paths.database)?;
    Agent::new(config, paths, store, model)
}

/// On a terminal, approvals are asked there; without one, nobody can approve and such actions are
/// refused (the model is told to ask in the chat window).
fn terminal_approver() -> Option<Approver> {
    use std::io::IsTerminal;
    if !std::io::stdin().is_terminal() {
        return None;
    }
    Some(Arc::new(|request: ApprovalRequest| {
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                eprint!("  ? {}\n    ¿Aprobar? [s/N] ", request.summary);
                let _ = std::io::stderr().flush();
                let mut answer = String::new();
                if std::io::stdin().read_line(&mut answer).is_err() {
                    return false;
                }
                matches!(
                    answer.trim().to_lowercase().as_str(),
                    "s" | "si" | "sí" | "y" | "yes"
                )
            })
            .await
            .unwrap_or(false)
        })
    }))
}

fn print_events(mut rx: mpsc::UnboundedReceiver<AgentEvent>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::ToolStart { name, input } => {
                    let preview: String = input.to_string().chars().take(160).collect();
                    eprintln!("  -> {name} {preview}");
                }
                AgentEvent::ToolEnd { name, ok } => {
                    eprintln!("  <- {name} {}", if ok { "ok" } else { "error" });
                }
            }
        }
    })
}

async fn run(cli: Cli, paths: Paths) -> Result<i32> {
    match cli.command {
        Command::Agent {
            message,
            session,
            model,
            json,
        } => {
            let agent = open_agent(&paths, model.as_deref())?;
            let (tx, rx) = mpsc::unbounded_channel();
            let printer = if json { None } else { Some(print_events(rx)) };
            let outcome = agent
                .run_turn(&session, &message, Some(tx), terminal_approver())
                .await;
            if let Some(printer) = printer {
                let _ = printer.await;
            }
            let outcome = outcome?;
            if json {
                println!("{}", serde_json::to_string_pretty(&outcome)?);
            } else {
                println!("{}", outcome.text);
            }
        }
        Command::Chat { session, model } => {
            let agent = open_agent(&paths, model.as_deref())?;
            eprintln!(
                "openclaw chat · session `{session}` · {} · Ctrl-D to quit",
                agent.model_ref()
            );
            let stdin = std::io::stdin();
            loop {
                eprint!("> ");
                std::io::stderr().flush()?;
                let mut line = String::new();
                if stdin.lock().read_line(&mut line)? == 0 {
                    break;
                }
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let (tx, rx) = mpsc::unbounded_channel();
                let printer = print_events(rx);
                let outcome = agent
                    .run_turn(&session, line, Some(tx), terminal_approver())
                    .await;
                let _ = printer.await;
                match outcome {
                    Ok(outcome) => println!("{}\n", outcome.text),
                    Err(error) => eprintln!("error: {error:#}\n"),
                }
            }
        }
        Command::Gateway {
            command: GatewayCommand::Token,
        } => {
            paths.ensure_state_dir()?;
            println!("{}", config::gateway_token(&paths)?);
        }
        Command::Gateway {
            command: GatewayCommand::Run { port, bind },
        } => {
            paths.ensure_state_dir()?;
            let mut cfg = Config::load(&paths)?;
            if let Some(port) = port {
                cfg.gateway.port = port;
            }
            if let Some(bind) = bind {
                cfg.gateway.bind = bind;
            }
            let ip = gateway::check_bind(
                &cfg.gateway.bind,
                cfg.gateway.auth.mode,
                cfg.gateway.allow_plaintext_lan,
            )?;
            let token = match cfg.gateway.auth.mode {
                AuthMode::Token => Some(config::gateway_token(&paths)?),
                AuthMode::None => None,
            };
            let store = Store::open(&paths.database)?;
            let agent = Arc::new(Agent::new(cfg.clone(), &paths, store, None)?);
            let state = gateway::GatewayState::new(agent, &cfg, token);
            gateway::serve(state, SocketAddr::new(ip, cfg.gateway.port)).await?;
        }
        Command::Sessions { command } => {
            paths.ensure_state_dir()?;
            let store = Store::open(&paths.database)?;
            match command {
                SessionsCommand::List => {
                    let sessions = store.list().await?;
                    if sessions.is_empty() {
                        println!("no sessions yet; start one with `openclaw agent -m \"hello\"`");
                    }
                    for s in sessions {
                        println!(
                            "{}\t{} messages\tupdated {}",
                            s.key, s.message_count, s.updated_at
                        );
                    }
                }
                SessionsCommand::History { key } => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&store.history(&key).await?)?
                    );
                }
                SessionsCommand::Reset { key } => {
                    if store.reset(&key).await? {
                        println!("session `{key}` deleted");
                    } else {
                        println!("session `{key}` did not exist");
                    }
                }
            }
        }
        Command::Config { command } => match command {
            ConfigCommand::Path => println!("{}", paths.config_file.display()),
            ConfigCommand::Show => {
                let cfg = Config::load(&paths)?;
                println!("{}", serde_json::to_string_pretty(&cfg)?);
            }
            ConfigCommand::Init => {
                paths.ensure_state_dir()?;
                if paths.config_file.exists() {
                    println!("config already exists at {}", paths.config_file.display());
                } else {
                    std::fs::write(&paths.config_file, config::STARTER_CONFIG)?;
                    println!("wrote {}", paths.config_file.display());
                }
                if !paths.env_file.exists() {
                    config::write_private(
                        &paths.env_file,
                        "# Provider keys (this file is private: mode 600)\n# ANTHROPIC_API_KEY=\n# OPENAI_API_KEY=\n",
                    )?;
                    println!(
                        "wrote {} (mode 600): put your API keys there",
                        paths.env_file.display()
                    );
                }
            }
        },
        Command::Telegram => {
            let cfg = Config::load(&paths)?;
            let agent = Arc::new(open_agent(&paths, None)?);
            openclaw::telegram::run(agent, cfg.telegram).await?;
        }
        Command::Tools { command } => {
            let cfg = Config::load(&paths)?;
            let workspace = cfg.workspace(&paths);
            let ctx = openclaw::tools::ToolContext::from_config(&cfg, workspace.clone());
            let launcher = if cfg.tools.sandbox_exec {
                std::env::current_exe().ok()
            } else {
                None
            };
            let mcp = openclaw::mcp::Mcp::new(&cfg.mcp, workspace, launcher);
            let mcp_denied = |name: &str| cfg.tools.deny.iter().any(|d| d == name);
            match command {
                ToolsCommand::List => {
                    for spec in openclaw::tools::specs(&ctx) {
                        println!("{}", spec.name);
                    }
                    for spec in mcp.specs().await {
                        if !mcp_denied(&spec.name) {
                            println!("{}", spec.name);
                        }
                    }
                }
                ToolsCommand::Call { name, input } => {
                    let input: serde_json::Value =
                        serde_json::from_str(&input).context("--input must be a JSON object")?;
                    // `run` applies the agent's rules: denied and unknown tools are refused.
                    std::fs::create_dir_all(&ctx.workspace).with_context(|| {
                        format!("cannot create workspace {}", ctx.workspace.display())
                    })?;
                    let result = if name.starts_with(openclaw::mcp::PREFIX) {
                        if mcp_denied(&name) {
                            Err(anyhow::anyhow!("tool `{name}` is disabled by tools.deny"))
                        } else {
                            // Starts the server and loads its tools first.
                            mcp.specs().await;
                            mcp.call(&name, &input).await
                        }
                    } else {
                        openclaw::tools::run(&name, &input, &ctx).await
                    };
                    match result {
                        Ok(output) => println!("{output}"),
                        Err(error) => {
                            eprintln!("error: {error:#}");
                            return Ok(1);
                        }
                    }
                }
            }
        }
        Command::Doctor { fix } => {
            let checks = openclaw::doctor::run(&paths).await;
            let mut failed = 0;
            for check in &checks {
                if !check.ok {
                    failed += 1;
                }
                println!(
                    "[{}] {}: {}",
                    if check.ok { "ok" } else { "!!" },
                    check.name,
                    check.detail
                );
            }
            let ctx = openclaw::apps::AppsContext::from_config(
                &Config::load(&paths).map(|c| c.tools).unwrap_or_default(),
            );
            if ctx.broker_socket.exists() {
                let result = if fix {
                    println!("-- reparando el sistema --");
                    openclaw::apps::system_repair(&ctx).await
                } else {
                    openclaw::apps::system_check(&ctx).await
                };
                match result {
                    Ok((body, code)) => {
                        println!("{}", body.trim_end());
                        if code != 0 {
                            failed += 1;
                        }
                    }
                    Err(error) => {
                        failed += 1;
                        println!("[!!] system: {error:#}");
                    }
                }
            } else if fix {
                println!(
                    "[!!] system: no system broker at {}; `--fix` repairs the OpenClaw OS only",
                    ctx.broker_socket.display()
                );
                failed += 1;
            } else {
                println!(
                    "[--] system: not checked (no system broker at {})",
                    ctx.broker_socket.display()
                );
            }
            return Ok(if failed == 0 { 0 } else { 1 });
        }
    }
    Ok(0)
}
