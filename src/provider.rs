//! Model providers. Each adapter translates the shared transcript into one wire
//! format: Anthropic Messages or OpenAI-compatible Chat Completions.

use crate::config::{ProviderKind, ResolvedModel};
use crate::message::{Block, Message, Role, ToolSpec, Usage};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::time::Duration;

pub struct CompletionRequest<'a> {
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub max_tokens: u32,
}

#[derive(Debug)]
pub struct Completion {
    pub message: Message,
    pub stop_reason: String,
    pub usage: Usage,
}

/// Provider failure with the facts a caller may show: never the request body or key.
#[derive(Debug)]
pub struct ProviderHttpError {
    pub provider: String,
    pub status: u16,
    pub preview: String,
}

impl std::fmt::Display for ProviderHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} returned HTTP {}: {}",
            self.provider, self.status, self.preview
        )
    }
}

impl std::error::Error for ProviderHttpError {}

/// Whether another model may succeed where this one failed. A request the provider rejected as
/// malformed (400, 413, 422) would fail the same way elsewhere, so it is not retried.
pub fn worth_fallback(error: &anyhow::Error) -> bool {
    match error.downcast_ref::<ProviderHttpError>() {
        Some(http) => !matches!(http.status, 400 | 413 | 422),
        None => true,
    }
}

#[derive(Clone)]
pub struct Provider {
    model: ResolvedModel,
    http: reqwest::Client,
}

impl Provider {
    pub fn new(model: ResolvedModel) -> Result<Self> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(600))
            .user_agent(concat!("openclaw-rs/", env!("CARGO_PKG_VERSION")))
            .build()
            .context("cannot build the HTTP client")?;
        Ok(Self { model, http })
    }

    pub fn model(&self) -> &ResolvedModel {
        &self.model
    }

    pub async fn complete(&self, request: &CompletionRequest<'_>) -> Result<Completion> {
        if self.model.kind == ProviderKind::Anthropic && self.model.api_key.is_none() {
            bail!(
                "no API key for provider `{}`: set {} in the shell or in ~/.openclaw/.env",
                self.model.provider,
                self.model
                    .api_key_env
                    .as_deref()
                    .unwrap_or("its key variable")
            );
        }
        match self.model.kind {
            ProviderKind::Anthropic => self.complete_anthropic(request).await,
            ProviderKind::Openai => self.complete_openai(request).await,
        }
    }

    async fn post(&self, url: String, body: Value, auth: Option<(&str, String)>) -> Result<Value> {
        let mut builder = self.http.post(&url).json(&body);
        if let Some((header, value)) = auth {
            builder = builder.header(header, value);
        }
        if self.model.kind == ProviderKind::Anthropic {
            builder = builder.header("anthropic-version", "2023-06-01");
        }
        let response = builder
            .send()
            .await
            .with_context(|| format!("cannot reach provider `{}`", self.model.provider))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .context("provider response was cut off")?;
        if !status.is_success() {
            let preview: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            return Err(ProviderHttpError {
                provider: self.model.provider.clone(),
                status: status.as_u16(),
                preview: preview.chars().take(300).collect(),
            }
            .into());
        }
        serde_json::from_str(&text).context("provider returned invalid JSON")
    }

    async fn complete_anthropic(&self, request: &CompletionRequest<'_>) -> Result<Completion> {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "input_schema": tool.input_schema,
                })
            })
            .collect();
        let mut body = json!({
            "model": self.model.model,
            "max_tokens": request.max_tokens,
            "system": request.system,
            "messages": request.messages,
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        let key = self.model.api_key.clone().unwrap_or_default();
        let value = self
            .post(
                format!("{}/v1/messages", self.model.base_url),
                body,
                Some(("x-api-key", key)),
            )
            .await?;
        let content: Vec<Block> = value
            .get("content")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("provider response has no content"))?
            .iter()
            // Thinking and other block kinds are not part of the shared transcript.
            .filter_map(|block| serde_json::from_value::<Block>(block.clone()).ok())
            .collect();
        let usage = Usage {
            input_tokens: value["usage"]["input_tokens"].as_u64().unwrap_or(0),
            output_tokens: value["usage"]["output_tokens"].as_u64().unwrap_or(0),
        };
        Ok(Completion {
            message: Message {
                role: Role::Assistant,
                content,
            },
            stop_reason: value["stop_reason"]
                .as_str()
                .unwrap_or("end_turn")
                .to_string(),
            usage,
        })
    }

    async fn complete_openai(&self, request: &CompletionRequest<'_>) -> Result<Completion> {
        let mut messages = vec![json!({ "role": "system", "content": request.system })];
        for message in request.messages {
            messages.extend(openai_messages(message));
        }
        let mut body = json!({ "model": self.model.model, "messages": messages });
        // api.openai.com reasoning models reject `max_tokens`; other servers expect it.
        let tokens_field = if self.model.base_url.contains("api.openai.com") {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[tokens_field] = json!(request.max_tokens);
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|tool| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                        }
                    })
                })
                .collect();
        }
        let auth = self
            .model
            .api_key
            .clone()
            .map(|key| ("authorization", format!("Bearer {key}")));
        let value = self
            .post(
                format!("{}/chat/completions", self.model.base_url),
                body,
                auth,
            )
            .await?;
        let choice = value
            .get("choices")
            .and_then(|c| c.get(0))
            .ok_or_else(|| anyhow!("provider response has no choices"))?;
        let reply = &choice["message"];
        let mut content = Vec::new();
        if let Some(text) = reply["content"].as_str()
            && !text.is_empty()
        {
            content.push(Block::Text {
                text: text.to_string(),
            });
        }
        if let Some(calls) = reply["tool_calls"].as_array() {
            for call in calls {
                let raw = call["function"]["arguments"].as_str().unwrap_or("{}");
                let input = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "_raw": raw }));
                content.push(Block::ToolUse {
                    id: call["id"].as_str().unwrap_or_default().to_string(),
                    name: call["function"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    input,
                });
            }
        }
        let finish = choice["finish_reason"].as_str().unwrap_or("stop");
        Ok(Completion {
            message: Message {
                role: Role::Assistant,
                content,
            },
            stop_reason: if finish == "tool_calls" {
                "tool_use"
            } else {
                "end_turn"
            }
            .to_string(),
            usage: Usage {
                input_tokens: value["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                output_tokens: value["usage"]["completion_tokens"].as_u64().unwrap_or(0),
            },
        })
    }
}

/// One transcript message can map to several OpenAI messages (each tool result is its own).
fn openai_messages(message: &Message) -> Vec<Value> {
    match message.role {
        Role::Assistant => {
            let text = message.text();
            let calls: Vec<Value> = message
                .tool_uses()
                .map(|(id, name, input)| {
                    json!({
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": input.to_string() },
                    })
                })
                .collect();
            let mut out = json!({ "role": "assistant", "content": if text.is_empty() { Value::Null } else { Value::String(text) } });
            if !calls.is_empty() {
                out["tool_calls"] = Value::Array(calls);
            }
            vec![out]
        }
        Role::User => {
            let mut out = Vec::new();
            let mut text = String::new();
            for block in &message.content {
                match block {
                    Block::Text { text: t } => text.push_str(t),
                    Block::ToolResult {
                        tool_use_id,
                        content,
                        ..
                    } => out.push(json!({
                        "role": "tool",
                        "tool_call_id": tool_use_id,
                        "content": content,
                    })),
                    Block::ToolUse { .. } => {}
                }
            }
            if !text.is_empty() {
                out.push(json!({ "role": "user", "content": text }));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_results_become_tool_messages() {
        let message = Message {
            role: Role::User,
            content: vec![Block::ToolResult {
                tool_use_id: "call_1".into(),
                content: "ok".into(),
                is_error: false,
            }],
        };
        let out = openai_messages(&message);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["role"], "tool");
        assert_eq!(out[0]["tool_call_id"], "call_1");
    }

    #[test]
    fn anthropic_blocks_round_trip() {
        let block: Block = serde_json::from_value(json!({
            "type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a"}
        }))
        .unwrap();
        assert_eq!(serde_json::to_value(&block).unwrap()["type"], "tool_use");
    }
}
