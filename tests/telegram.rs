//! Telegram channel end to end: a local fake Bot API and a fake model drive the real bot loop.

use axum::extract::{Path, State};
use axum::routing::post;
use axum::{Json, Router};
use openclaw::agent::Agent;
use openclaw::config::{Config, Paths, ProviderConfig, ProviderKind, TelegramConfig};
use openclaw::store::Store;
use openclaw::telegram::{self, Bot};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOKEN: &str = "123456:TEST-token";

#[derive(Default)]
struct FakeTelegram {
    updates: Mutex<VecDeque<Value>>,
    sent: Mutex<Vec<(String, Value)>>,
    next_update: Mutex<i64>,
}

impl FakeTelegram {
    fn push(&self, kind: &str, body: Value) {
        let mut next = self.next_update.lock().unwrap();
        *next += 1;
        self.updates
            .lock()
            .unwrap()
            .push_back(json!({ "update_id": *next, kind: body }));
    }

    fn message(&self, chat: i64, text: &str) {
        self.push(
            "message",
            json!({ "message_id": 1, "chat": { "id": chat }, "text": text }),
        );
    }

    fn sent_to(&self, chat: i64) -> Vec<Value> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, b)| m == "sendMessage" && b["chat_id"] == chat)
            .map(|(_, b)| b.clone())
            .collect()
    }
}

async fn bot_api(
    State(fake): State<Arc<FakeTelegram>>,
    Path((bot, method)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> Json<Value> {
    if bot != format!("bot{TOKEN}") {
        return Json(json!({ "ok": false, "description": "Unauthorized" }));
    }
    let result = match method.as_str() {
        "getMe" => json!({ "id": 1, "username": "openclaw_test_bot" }),
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap_or(0);
            let ready: Vec<Value> = {
                let mut queue = fake.updates.lock().unwrap();
                queue.retain(|u| u["update_id"].as_i64().unwrap() >= offset);
                queue.drain(..).collect()
            };
            if ready.is_empty() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            json!(ready)
        }
        "sendMessage" => {
            fake.sent.lock().unwrap().push((method.clone(), body));
            json!({ "message_id": 77, "chat": { "id": 0 } })
        }
        _ => {
            fake.sent.lock().unwrap().push((method.clone(), body));
            json!(true)
        }
    };
    Json(json!({ "ok": true, "result": result }))
}

/// Fake model: runs `exec`, then reports what it printed.
async fn fake_model(State(calls): State<Arc<AtomicUsize>>, Json(body): Json<Value>) -> Json<Value> {
    calls.fetch_add(1, Ordering::SeqCst);
    let last = body["messages"].as_array().unwrap().last().unwrap().clone();
    if let Some(result) = last["content"]
        .as_array()
        .and_then(|blocks| blocks.iter().find(|b| b["type"] == "tool_result"))
    {
        return Json(json!({
            "content": [{ "type": "text", "text": format!("final: {}", result["content"]) }],
            "stop_reason": "end_turn",
            "usage": { "input_tokens": 1, "output_tokens": 1 }
        }));
    }
    Json(json!({
        "content": [{ "type": "tool_use", "id": "x1", "name": "exec", "input": { "command": "echo tg-ok" } }],
        "stop_reason": "tool_use",
        "usage": { "input_tokens": 1, "output_tokens": 1 }
    }))
}

async fn wait_for<T>(mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..200 {
        if let Some(value) = check() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting");
}

#[tokio::test]
async fn bot_answers_allowed_chats_and_asks_with_buttons() {
    let fake = Arc::new(FakeTelegram::default());
    let telegram_addr = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/{bot}/{method}", post(bot_api))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    };
    let model_calls = Arc::new(AtomicUsize::new(0));
    let model_addr = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/v1/messages", post(fake_model))
            .with_state(model_calls.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    };

    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::from_state_dir(dir.path().to_path_buf());
    paths.ensure_state_dir().unwrap();
    let mut config = Config::default();
    config.providers.insert(
        "fake".into(),
        ProviderConfig {
            kind: ProviderKind::Anthropic,
            base_url: Some(format!("http://{model_addr}")),
            api_key_env: Some("OPENCLAW_TEST_FAKE_KEY".into()),
        },
    );
    // SAFETY: tests only set this fixed test-only variable to the same value.
    unsafe { std::env::set_var("OPENCLAW_TEST_FAKE_KEY", "test-key") };
    config.agent.model = "fake/m".into();
    config.tools.sandbox_exec = false;
    let agent =
        Arc::new(Agent::new(config, &paths, Store::open(&paths.database).unwrap(), None).unwrap());
    let telegram_config = TelegramConfig {
        allowed_chat_ids: vec![42],
        api_base: format!("http://{telegram_addr}"),
        ..TelegramConfig::default()
    };
    let bot = Bot::new(&telegram_config.api_base, TOKEN).unwrap();
    let running = tokio::spawn(telegram::run_with(agent, bot, telegram_config));

    // A stranger gets only their chat id, once; the model is never called.
    fake.message(999, "hola");
    fake.message(999, "otra vez");
    let told = wait_for(|| fake.sent_to(999).first().cloned()).await;
    assert!(told["text"].as_str().unwrap().contains("999"), "{told}");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.sent_to(999).len(), 1);
    assert_eq!(model_calls.load(Ordering::SeqCst), 0);

    fake.message(42, "/id");
    wait_for(|| {
        fake.sent_to(42)
            .iter()
            .any(|m| m["text"] == "Id de este chat: 42")
            .then_some(())
    })
    .await;

    // The owner asks; `exec` needs approval → a message with buttons.
    fake.message(42, "corre algo");
    let ask = wait_for(|| {
        fake.sent_to(42)
            .into_iter()
            .find(|m| m.get("reply_markup").is_some())
    })
    .await;
    assert!(
        ask["text"].as_str().unwrap().contains("echo tg-ok"),
        "{ask}"
    );
    let approve = ask["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(approve.ends_with(":1"));

    // A press from another chat does not count.
    fake.push(
        "callback_query",
        json!({ "id": "q1", "data": approve, "message": { "message_id": 77, "chat": { "id": 999 }, "text": "x" } }),
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !fake
            .sent_to(42)
            .iter()
            .any(|m| m["text"].as_str().unwrap_or("").starts_with("final:"))
    );

    // The owner's press runs the command and the reply arrives.
    fake.push(
        "callback_query",
        json!({ "id": "q2", "data": approve, "message": { "message_id": 77, "chat": { "id": 42 }, "text": "¿Apruebas?" } }),
    );
    let reply = wait_for(|| {
        fake.sent_to(42)
            .into_iter()
            .find(|m| m["text"].as_str().is_some_and(|t| t.starts_with("final:")))
    })
    .await;
    assert!(reply["text"].as_str().unwrap().contains("tg-ok"), "{reply}");
    let answered: Vec<Value> = fake
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(m, _)| m == "answerCallbackQuery")
        .map(|(_, b)| b.clone())
        .collect();
    assert!(
        answered
            .iter()
            .any(|b| b["callback_query_id"] == "q2" && b["text"] == "Aprobado")
    );
    assert!(
        answered
            .iter()
            .any(|b| b["callback_query_id"] == "q1" && b["text"] != "Aprobado")
    );
    running.abort();
}
