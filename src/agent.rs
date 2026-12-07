//! Agent loop: the single owner of a run. It loads the transcript, calls the model,
//! executes tool calls, and persists every step. Runs on the same session are
//! serialized in arrival order so transcripts never interleave.

use crate::approval::{self, ApprovalRequest, Approver};
use crate::config::{Config, Paths};
use crate::message::{Block, Message, Role, Usage};
use crate::provider::{CompletionRequest, Provider};
use crate::store::Store;
use crate::tools::{self, ToolContext};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{Mutex, Semaphore, mpsc};

const BASE_SYSTEM_PROMPT: &str = "You are OpenClaw, the assistant built into the user's computer. You do real work \
on it with your tools: files, shell commands, the system apps (database, invoicing, memory, office) and the \
system's health (`system` checks and repairs). Answer in the user's language.\n\
Guide the user: say briefly what you are going to do and why, do it, then report what changed and how you \
checked it. When the request is ambiguous or a choice is theirs (which app, which data, anything that cannot \
be undone), ask before acting. Actions that change the system (shell commands, starting or stopping apps, \
repairs) wait for the user's approval in the chat window; if one is declined, ask what they want instead. \
Never invent results: report only what a tool returned. When a tool fails, read the error and adjust \
instead of repeating the same call.";

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AgentEvent {
    ToolStart { name: String, input: Value },
    ToolEnd { name: String, ok: bool },
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnOutcome {
    pub text: String,
    pub stop_reason: String,
    pub usage: Usage,
    pub tool_calls: u32,
}

pub struct Agent {
    config: Config,
    provider: Provider,
    store: Store,
    tool_ctx: ToolContext,
    session_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Runs talking to the model at the same time (`agent.maxConcurrentRuns`).
    runs: Arc<Semaphore>,
}

impl Agent {
    pub fn new(
        config: Config,
        paths: &Paths,
        store: Store,
        model_override: Option<&str>,
    ) -> Result<Self> {
        let model_ref = model_override.unwrap_or(&config.agent.model).to_string();
        let provider = Provider::new(config.resolve_model(&model_ref)?)?;
        let workspace = config.workspace(paths);
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("cannot create workspace {}", workspace.display()))?;
        let tool_ctx = ToolContext::from_config(&config, workspace);
        let runs = Arc::new(Semaphore::new(config.agent.max_concurrent_runs.max(1)));
        Ok(Self {
            config,
            provider,
            store,
            tool_ctx,
            session_locks: Mutex::new(HashMap::new()),
            runs,
        })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn model_ref(&self) -> String {
        let model = self.provider.model();
        format!("{}/{}", model.provider, model.model)
    }

    fn system_prompt(&self) -> String {
        let mut prompt = BASE_SYSTEM_PROMPT.to_string();
        prompt.push_str(&format!(
            "\nWorkspace: {}",
            self.tool_ctx.workspace.display()
        ));
        if let Some(extra) = &self.config.agent.system_prompt {
            prompt.push_str("\n\n");
            prompt.push_str(extra);
        }
        prompt
    }

    async fn session_lock(&self, key: &str) -> Arc<Mutex<()>> {
        self.session_locks
            .lock()
            .await
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    /// Run one user turn to completion. Tool progress goes to `events` when given; actions that
    /// need the user's go-ahead are asked through `approver` (refused when there is none).
    pub async fn run_turn(
        &self,
        session_key: &str,
        user_text: &str,
        events: Option<mpsc::UnboundedSender<AgentEvent>>,
        approver: Option<Approver>,
    ) -> Result<TurnOutcome> {
        crate::store::validate_session_key(session_key)?;
        let lock = self.session_lock(session_key).await;
        let result = {
            let _guard = lock.lock().await;
            let _permit = self
                .runs
                .acquire()
                .await
                .context("agent is shutting down")?;
            self.turn(session_key, user_text, events, approver).await
        };
        // Forget the session's lock once nobody else holds or waits for it.
        let mut locks = self.session_locks.lock().await;
        if Arc::strong_count(&lock) == 2 {
            locks.remove(session_key);
        }
        result
    }

    async fn turn(
        &self,
        session_key: &str,
        user_text: &str,
        events: Option<mpsc::UnboundedSender<AgentEvent>>,
        approver: Option<Approver>,
    ) -> Result<TurnOutcome> {
        let mut history = self.store.history(session_key).await?;
        let user = Message::user_text(user_text);
        self.store.append(session_key, vec![user.clone()]).await?;
        history.push(user);

        let system = self.system_prompt();
        let specs = tools::specs(&self.tool_ctx);
        let mut usage = Usage::default();
        let mut tool_calls = 0;
        let max_turns = self.config.agent.max_turns.max(1);

        for _ in 0..max_turns {
            let completion = self
                .provider
                .complete(&CompletionRequest {
                    system: &system,
                    messages: &history,
                    tools: &specs,
                    max_tokens: self.config.agent.max_tokens,
                })
                .await?;
            usage.add(completion.usage);
            let reply = completion.message;
            self.store.append(session_key, vec![reply.clone()]).await?;
            history.push(reply.clone());

            let calls: Vec<(String, String, Value)> = reply
                .tool_uses()
                .map(|(id, name, input)| (id.to_string(), name.to_string(), input.clone()))
                .collect();
            if calls.is_empty() {
                return Ok(TurnOutcome {
                    text: reply.text(),
                    stop_reason: completion.stop_reason,
                    usage,
                    tool_calls,
                });
            }

            let mut results = Vec::with_capacity(calls.len());
            for (id, name, input) in calls {
                tool_calls += 1;
                if let Some(tx) = &events {
                    let _ = tx.send(AgentEvent::ToolStart {
                        name: name.clone(),
                        input: input.clone(),
                    });
                }
                let outcome = match approval::needs_approval(&name, &input, &self.config.tools) {
                    None => tools::run(&name, &input, &self.tool_ctx).await,
                    Some(summary) => match &approver {
                        None => Err(anyhow::anyhow!(approval::NO_APPROVER)),
                        Some(approve) => {
                            let request = ApprovalRequest {
                                tool: name.clone(),
                                input: input.clone(),
                                summary,
                            };
                            if approve(request).await {
                                tools::run(&name, &input, &self.tool_ctx).await
                            } else {
                                Err(anyhow::anyhow!(approval::DECLINED))
                            }
                        }
                    },
                };
                let ok = outcome.is_ok();
                if let Some(tx) = &events {
                    let _ = tx.send(AgentEvent::ToolEnd {
                        name: name.clone(),
                        ok,
                    });
                }
                let content = match outcome {
                    Ok(text) => text,
                    Err(error) => format!("error: {error:#}"),
                };
                results.push(Block::ToolResult {
                    tool_use_id: id,
                    content,
                    is_error: !ok,
                });
            }
            let results = Message {
                role: Role::User,
                content: results,
            };
            self.store
                .append(session_key, vec![results.clone()])
                .await?;
            history.push(results);
        }

        Ok(TurnOutcome {
            text: format!(
                "Stopped after {max_turns} model calls without a final answer (agent.maxTurns). \
                 Send another message to continue."
            ),
            stop_reason: "max_turns".to_string(),
            usage,
            tool_calls,
        })
    }
}
