//! Telegram channel: the agent as a Telegram bot (`openclaw telegram`).
//!
//! Outbound only: the bot asks Telegram for new messages (long polling `getUpdates`), so no port
//! is opened on this machine. Only chats in `telegram.allowedChatIds` reach the agent; any other
//! chat gets just its own id back, once, so the owner can add it. Each chat is its own session
//! (`agent:main:telegram:<chat id>`). Actions that need approval arrive as a message with
//! Aprobar / Rechazar buttons; only the same allowed chat can answer, and no answer within
//! `approvalTimeoutSecs` counts as declined. The bot token never appears in logs or errors.

use crate::agent::Agent;
use crate::approval::{ApprovalRequest, Approver};
use crate::config::TelegramConfig;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;

/// Seconds Telegram holds a `getUpdates` request open when there is nothing new.
const POLL_SECS: u64 = 50;
/// Telegram's limit is 4096 characters per message.
const MAX_MESSAGE_CHARS: usize = 4000;
const HELP: &str = "Soy OpenClaw, el asistente de este equipo. Escríbeme lo que necesites.\n\
/nuevo empieza una conversación nueva · /id muestra el id de este chat.\n\
Antes de cambiar el sistema te pediré aprobación con botones.";

/// Bot API client. Errors never carry the request URL, which holds the token.
#[derive(Clone)]
pub struct Bot {
    http: reqwest::Client,
    base: String,
}

impl Bot {
    pub fn new(api_base: &str, token: &str) -> Result<Self> {
        if token.trim().is_empty() || token.contains('/') || token.contains(char::is_whitespace) {
            bail!("the Telegram bot token is empty or malformed");
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(POLL_SECS + 20))
            .build()
            .context("cannot build the HTTP client")?;
        Ok(Self {
            http,
            base: format!("{}/bot{}", api_base.trim_end_matches('/'), token.trim()),
        })
    }

    pub async fn call(&self, method: &str, body: &Value) -> Result<Value> {
        let response = self
            .http
            .post(format!("{}/{method}", self.base))
            .json(body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("Telegram {method}: {}", e.without_url()))?;
        let status = response.status();
        let reply: Value = response
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("Telegram {method}: {}", e.without_url()))?;
        if reply.get("ok").and_then(Value::as_bool) != Some(true) {
            bail!(
                "Telegram {method} failed ({status}): {}",
                reply
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("no description")
            );
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn send_text(&self, chat: i64, text: &str) {
        for chunk in chunks(text, MAX_MESSAGE_CHARS) {
            if let Err(error) = self
                .call("sendMessage", &json!({ "chat_id": chat, "text": chunk }))
                .await
            {
                tracing::warn!("{error:#}");
            }
        }
    }
}

/// Split at character boundaries, preferring line breaks.
fn chunks(text: &str, max: usize) -> Vec<String> {
    let text = if text.trim().is_empty() {
        "(sin texto)"
    } else {
        text
    };
    let mut out = Vec::new();
    let mut current = String::new();
    for line in text.split_inclusive('\n') {
        if current.chars().count() + line.chars().count() > max && !current.is_empty() {
            out.push(std::mem::take(&mut current));
        }
        if line.chars().count() > max {
            let chars: Vec<char> = line.chars().collect();
            for piece in chars.chunks(max) {
                out.push(piece.iter().collect());
            }
        } else {
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn session_key(chat: i64) -> String {
    format!("agent:main:telegram:{chat}")
}

type Pending = Arc<Mutex<HashMap<String, (i64, oneshot::Sender<bool>)>>>;

struct Channel {
    agent: Arc<Agent>,
    bot: Bot,
    config: TelegramConfig,
    pending: Pending,
    /// Unknown chats already told their id.
    told: Mutex<HashSet<i64>>,
}

/// Run the bot until the process stops.
/// Variable (in the private `.env`) with more allowed chat ids, comma-separated; added to
/// `telegram.allowedChatIds` so the owner can allow a chat with `openclaw-setkey`.
pub const ALLOWED_ENV: &str = "TELEGRAM_ALLOWED_CHAT_IDS";

/// Chat ids in `TELEGRAM_ALLOWED_CHAT_IDS` (invalid entries are skipped and logged).
pub fn chats_from_env(value: &str) -> Vec<i64> {
    value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .filter_map(|entry| match entry.parse::<i64>() {
            Ok(id) => Some(id),
            Err(_) => {
                tracing::warn!("{ALLOWED_ENV}: `{entry}` is not a chat id; ignored");
                None
            }
        })
        .collect()
}

pub async fn run(agent: Arc<Agent>, mut config: TelegramConfig) -> Result<()> {
    if let Ok(extra) = std::env::var(ALLOWED_ENV) {
        for chat in chats_from_env(&extra) {
            if !config.allowed_chat_ids.contains(&chat) {
                config.allowed_chat_ids.push(chat);
            }
        }
    }
    let token = std::env::var(&config.token_env).with_context(|| {
        format!(
            "set {} (the token from @BotFather) in the private .env",
            config.token_env
        )
    })?;
    let bot = Bot::new(&config.api_base, &token)?;
    drop(token);
    run_with(agent, bot, config).await
}

pub async fn run_with(agent: Arc<Agent>, bot: Bot, config: TelegramConfig) -> Result<()> {
    let me = bot.call("getMe", &json!({})).await?;
    let username = me
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("?")
        .to_string();
    let allowed = config.allowed_chat_ids.len();
    tracing::info!("telegram bot @{username} listening ({allowed} allowed chats)");
    if config.allowed_chat_ids.is_empty() {
        tracing::warn!(
            "telegram.allowedChatIds is empty: nobody can use the bot; write to it to learn your chat id"
        );
    }
    let channel = Arc::new(Channel {
        agent,
        bot,
        config,
        pending: Arc::default(),
        told: Mutex::default(),
    });
    let mut offset: i64 = 0;
    let mut failures: u32 = 0;
    loop {
        let updates = channel
            .bot
            .call(
                "getUpdates",
                &json!({
                    "offset": offset,
                    "timeout": POLL_SECS,
                    "allowed_updates": ["message", "callback_query"],
                }),
            )
            .await;
        let updates = match updates {
            Ok(updates) => {
                failures = 0;
                updates
            }
            Err(error) => {
                failures = (failures + 1).min(6);
                let wait = Duration::from_secs(1 << failures);
                tracing::warn!("{error:#}; retrying in {}s", wait.as_secs());
                tokio::time::sleep(wait).await;
                continue;
            }
        };
        for update in updates.as_array().into_iter().flatten() {
            if let Some(id) = update.get("update_id").and_then(Value::as_i64) {
                offset = offset.max(id + 1);
            }
            if let Some(message) = update.get("message") {
                channel.clone().on_message(message).await;
            } else if let Some(query) = update.get("callback_query") {
                channel.on_callback(query).await;
            }
        }
    }
}

impl Channel {
    fn allowed(&self, chat: i64) -> bool {
        self.config.allowed_chat_ids.contains(&chat)
    }

    async fn on_message(self: Arc<Self>, message: &Value) {
        let Some(chat) = message.pointer("/chat/id").and_then(Value::as_i64) else {
            return;
        };
        if !self.allowed(chat) {
            let first = self
                .told
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(chat);
            if first {
                tracing::warn!("telegram: message from chat {chat}, not in allowedChatIds");
                self.bot
                    .send_text(
                        chat,
                        &format!(
                            "Este chat no está autorizado. Su id es {chat}: el administrador debe \
                             añadirlo a telegram.allowedChatIds."
                        ),
                    )
                    .await;
            }
            return;
        }
        let Some(text) = message.get("text").and_then(Value::as_str) else {
            self.bot
                .send_text(chat, "Por ahora solo entiendo mensajes de texto.")
                .await;
            return;
        };
        let text = text.trim().to_string();
        let command = text
            .split_whitespace()
            .next()
            .unwrap_or("")
            .split('@')
            .next()
            .unwrap_or("");
        match command {
            "/start" | "/help" | "/ayuda" => return self.bot.send_text(chat, HELP).await,
            "/id" => {
                return self
                    .bot
                    .send_text(chat, &format!("Id de este chat: {chat}"))
                    .await;
            }
            "/nuevo" | "/new" | "/reset" => {
                let reply = match self.agent.store().reset(&session_key(chat)).await {
                    Ok(_) => "Conversación nueva.".to_string(),
                    Err(error) => format!("No pude reiniciar la conversación: {error:#}"),
                };
                return self.bot.send_text(chat, &reply).await;
            }
            _ => {}
        }
        if text.is_empty() {
            return;
        }
        // The turn runs on its own so the poll loop keeps reading (approval buttons arrive there).
        tokio::spawn(async move { self.turn(chat, &text).await });
    }

    async fn turn(&self, chat: i64, text: &str) {
        let typing = {
            let bot = self.bot.clone();
            tokio::spawn(async move {
                loop {
                    let _ = bot
                        .call(
                            "sendChatAction",
                            &json!({ "chat_id": chat, "action": "typing" }),
                        )
                        .await;
                    tokio::time::sleep(Duration::from_secs(4)).await;
                }
            })
        };
        let outcome = self
            .agent
            .run_turn(&session_key(chat), text, None, Some(self.approver(chat)))
            .await;
        typing.abort();
        let reply = match outcome {
            Ok(outcome) => outcome.text,
            Err(error) => {
                tracing::warn!("telegram turn failed: {error:#}");
                let mut message = format!("{error:#}");
                if message.chars().count() > 300 {
                    message = message.chars().take(300).collect::<String>() + "…";
                }
                format!("No pude completar la petición: {message}")
            }
        };
        self.bot.send_text(chat, &reply).await;
    }

    fn approver(&self, chat: i64) -> Approver {
        let bot = self.bot.clone();
        let pending = self.pending.clone();
        let timeout = Duration::from_secs(self.config.approval_timeout_secs.max(10));
        Arc::new(move |request: ApprovalRequest| {
            let bot = bot.clone();
            let pending = pending.clone();
            Box::pin(async move {
                let id = uuid::Uuid::new_v4().simple().to_string();
                let (tx, rx) = oneshot::channel();
                pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id.clone(), (chat, tx));
                let mut summary = request.summary.clone();
                if summary.chars().count() > 3000 {
                    summary = summary.chars().take(3000).collect::<String>() + "…";
                }
                let sent = bot
                    .call(
                        "sendMessage",
                        &json!({
                            "chat_id": chat,
                            "text": format!("¿Apruebas esta acción?\n\n{summary}"),
                            "reply_markup": { "inline_keyboard": [[
                                { "text": "Aprobar", "callback_data": format!("ap:{id}:1") },
                                { "text": "Rechazar", "callback_data": format!("ap:{id}:0") },
                            ]] },
                        }),
                    )
                    .await;
                if let Err(error) = sent {
                    tracing::warn!("{error:#}");
                    pending
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&id);
                    return false;
                }
                match tokio::time::timeout(timeout, rx).await {
                    Ok(Ok(answer)) => answer,
                    _ => {
                        pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .remove(&id);
                        bot.send_text(chat, "La aprobación expiró: no hice nada.")
                            .await;
                        false
                    }
                }
            })
        })
    }

    async fn on_callback(&self, query: &Value) {
        let query_id = query.get("id").and_then(Value::as_str).unwrap_or("");
        let chat = query.pointer("/message/chat/id").and_then(Value::as_i64);
        let data = query.get("data").and_then(Value::as_str).unwrap_or("");
        let parsed = data
            .strip_prefix("ap:")
            .and_then(|rest| rest.rsplit_once(':'))
            .and_then(|(id, answer)| match answer {
                "1" => Some((id.to_string(), true)),
                "0" => Some((id.to_string(), false)),
                _ => None,
            });
        let mut note = "Esta solicitud ya no está pendiente.";
        if let (Some(chat), Some((id, approved))) = (chat, parsed) {
            if self.allowed(chat) {
                let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                // Only the chat that was asked can answer.
                if pending.get(&id).is_some_and(|(asked, _)| *asked == chat)
                    && let Some((_, tx)) = pending.remove(&id)
                {
                    let _ = tx.send(approved);
                    note = if approved { "Aprobado" } else { "Rechazado" };
                }
            }
            if note != "Esta solicitud ya no está pendiente."
                && let Some(message_id) = query.pointer("/message/message_id")
            {
                let original = query
                    .pointer("/message/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let _ = self
                    .bot
                    .call(
                        "editMessageText",
                        &json!({
                            "chat_id": chat,
                            "message_id": message_id,
                            "text": format!("{original}\n\n→ {note}"),
                        }),
                    )
                    .await;
            }
        }
        let _ = self
            .bot
            .call(
                "answerCallbackQuery",
                &json!({ "callback_query_id": query_id, "text": note }),
            )
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_replies_are_split() {
        assert_eq!(chunks("hola", 10), ["hola"]);
        let parts = chunks(&"a\n".repeat(30), 10);
        assert!(parts.iter().all(|p| p.chars().count() <= 10));
        assert_eq!(parts.concat(), "a\n".repeat(30));
        let parts = chunks(&"ñ".repeat(25), 10);
        assert_eq!(parts.len(), 3);
        assert_eq!(chunks("  ", 20), ["(sin texto)"]);
    }

    #[test]
    fn chat_ids_from_the_environment() {
        assert_eq!(chats_from_env("42, -100123,,x"), [42, -100123]);
    }

    #[test]
    fn malformed_tokens_are_refused() {
        assert!(Bot::new("https://api.telegram.org", "").is_err());
        assert!(Bot::new("https://api.telegram.org", "a/b").is_err());
        assert!(Bot::new("https://api.telegram.org", "123:abc").is_ok());
    }
}
