//! Session store: the single owner of transcript state, backed by SQLite.
//! All database work runs on blocking threads so the async runtime never stalls.

use crate::message::Message;
use anyhow::{Context, Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};

const SCHEMA_VERSION: i64 = 1;

#[derive(Clone)]
pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub key: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: i64,
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub fn validate_session_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 200 || key.chars().any(char::is_control) {
        bail!("session key must be 1-200 printable characters");
    }
    Ok(())
}

impl Store {
    /// Open (creating if needed) and migrate the database. Runs once at startup.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)
            .with_context(|| format!("cannot open database {}", path.display()))?;
        crate::config::restrict_permissions(path, 0o600)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            bail!(
                "database schema {version} is newer than this binary supports ({SCHEMA_VERSION}); \
                 update openclaw-rs"
            );
        }
        if version < 1 {
            conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS sessions (
                   key TEXT PRIMARY KEY,
                   created_at INTEGER NOT NULL,
                   updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS messages (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   session_key TEXT NOT NULL REFERENCES sessions(key) ON DELETE CASCADE,
                   role TEXT NOT NULL,
                   content TEXT NOT NULL,
                   created_at INTEGER NOT NULL
                 );
                 CREATE INDEX IF NOT EXISTS messages_by_session ON messages(session_key, id);
                 PRAGMA user_version = 1;
                 COMMIT;",
            )?;
        }
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn with<T, F>(&self, work: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| anyhow::anyhow!("database lock poisoned"))?;
            work(&mut guard)
        })
        .await
        .context("database worker stopped")?
    }

    /// Append messages to a session atomically, creating the session if needed.
    pub async fn append(&self, key: &str, messages: Vec<Message>) -> Result<()> {
        validate_session_key(key)?;
        let key = key.to_string();
        let encoded: Vec<(String, String)> = messages
            .iter()
            .map(|m| {
                Ok((
                    m.role.as_str().to_string(),
                    serde_json::to_string(&m.content)?,
                ))
            })
            .collect::<Result<_>>()?;
        self.with(move |conn| {
            let now = now_ms();
            let tx = conn.transaction()?;
            tx.execute(
                "INSERT INTO sessions(key, created_at, updated_at) VALUES (?1, ?2, ?2)
                 ON CONFLICT(key) DO UPDATE SET updated_at = excluded.updated_at",
                params![key, now],
            )?;
            for (role, content) in &encoded {
                tx.execute(
                    "INSERT INTO messages(session_key, role, content, created_at) VALUES (?1, ?2, ?3, ?4)",
                    params![key, role, content, now],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn history(&self, key: &str) -> Result<Vec<Message>> {
        validate_session_key(key)?;
        let key = key.to_string();
        self.with(move |conn| {
            let mut stmt = conn
                .prepare("SELECT role, content FROM messages WHERE session_key = ?1 ORDER BY id")?;
            let rows = stmt.query_map(params![key], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (role, content) = row?;
                let role = serde_json::from_value(serde_json::Value::String(role))?;
                out.push(Message {
                    role,
                    content: serde_json::from_str(&content)?,
                });
            }
            Ok(out)
        })
        .await
    }

    pub async fn list(&self) -> Result<Vec<SessionRow>> {
        self.with(|conn| {
            let mut stmt = conn.prepare(
                "SELECT s.key, s.created_at, s.updated_at,
                        (SELECT COUNT(*) FROM messages m WHERE m.session_key = s.key)
                 FROM sessions s ORDER BY s.updated_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(SessionRow {
                    key: row.get(0)?,
                    created_at: row.get(1)?,
                    updated_at: row.get(2)?,
                    message_count: row.get(3)?,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
    }

    /// Delete a session and its transcript. Returns whether it existed.
    pub async fn reset(&self, key: &str) -> Result<bool> {
        validate_session_key(key)?;
        let key = key.to_string();
        self.with(move |conn| {
            Ok(conn.execute("DELETE FROM sessions WHERE key = ?1", params![key])? > 0)
        })
        .await
    }

    pub async fn integrity_check(&self) -> Result<String> {
        self.with(|conn| {
            Ok(conn
                .query_row("PRAGMA integrity_check", [], |row| row.get::<_, String>(0))
                .optional()?
                .unwrap_or_else(|| "unknown".into()))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Message;

    #[tokio::test]
    async fn append_history_list_reset() {
        let store = Store::open_in_memory().unwrap();
        store
            .append("main", vec![Message::user_text("hi")])
            .await
            .unwrap();
        store
            .append("main", vec![Message::user_text("again")])
            .await
            .unwrap();
        let history = store.history("main").await.unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[1].text(), "again");
        let list = store.list().await.unwrap();
        assert_eq!(list[0].key, "main");
        assert_eq!(list[0].message_count, 2);
        assert!(store.reset("main").await.unwrap());
        assert!(store.history("main").await.unwrap().is_empty());
        assert!(!store.reset("main").await.unwrap());
    }

    #[tokio::test]
    async fn persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db.sqlite");
        Store::open(&path)
            .unwrap()
            .append("k", vec![Message::user_text("x")])
            .await
            .unwrap();
        let reopened = Store::open(&path).unwrap();
        assert_eq!(reopened.history("k").await.unwrap().len(), 1);
        assert_eq!(reopened.integrity_check().await.unwrap(), "ok");
    }

    #[test]
    fn rejects_bad_keys() {
        assert!(validate_session_key("").is_err());
        assert!(validate_session_key("a\nb").is_err());
        assert!(validate_session_key("agent:main:telegram").is_ok());
    }
}
