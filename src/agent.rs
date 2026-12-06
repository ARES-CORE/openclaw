//! Agent loop: the single owner of a run. It loads the transcript, calls the model,
//! executes tool calls, and persists every step. Runs on the same session are
//! serialized in arrival order so transcripts never interleave.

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
use std::time::Duration;
use tokio::sync::{Mutex, mpsc};

const BASE_SYSTEM_PROMPT: &str = "You are OpenClaw, a personal assistant that does real work on the user's computer. \
Use the tools to inspect and change files and run commands; prefer doing the task over describing it. \
Be concise. When a tool fails, read the error and adjust instead of repeating the same call.";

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
        let tool_ctx = ToolContext {
            workspace,
            confine: config.tools.confine_to_workspace,
            exec_timeout: Duration::from_secs(config.tools.exec_timeout_secs.max(1)),
            deny: config.tools.deny.clone(),
        };
        Ok(Self {
            config,
            provider,
            store,
            tool_ctx,
            session_locks: Mutex::new(HashMap::new()),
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

    /// Run one user turn to completion. Tool progress goes to `events` when given.
    pub async fn run_turn(
        &self,
        session_key: &str,
        user_text: &str,
        events: Option<mpsc::UnboundedSender<AgentEvent>>,
    ) -> Result<TurnOutcome> {
        crate::store::validate_session_key(session_key)?;
        let lock = self.session_lock(session_key).await;
        let _guard = lock.lock().await;

        let mut history = self.store.history(session_key).await?;
        let user = Message::user_text(user_text);
        self.store.append(session_key, vec![user.clone()]).await?;
        history.push(user);

        let system = self.system_prompt();
        let specs = tools::specs(&self.tool_ctx.deny);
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
                let outcome = tools::run(&name, &input, &self.tool_ctx).await;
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
