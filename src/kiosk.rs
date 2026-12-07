//! App kiosk of the chat window.
//!
//! * System apps (`openclaw-apps`): listed, enabled and disabled through the root broker. The person
//!   clicking in the chat window is the approval.
//! * The user's own apps: web apps the agent builds in `<workspace>/apps/<name>/` (an `index.html`
//!   and an `app.json` with `name` and `description`). The Gateway serves one at `/apps/<name>/`
//!   only after the user publishes it from the kiosk, and always as a sandboxed document with an
//!   opaque origin: its scripts cannot read the chat window's token, and its requests to the Gateway
//!   carry `Origin: null`, which the WebSocket refuses.

use crate::apps::{self, AppsContext};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

pub const MAX_APP_FILE: u64 = 16 * 1024 * 1024;
const MANIFEST: &str = "app.json";

/// Headers every published user app is served with.
pub const USER_APP_CSP: &str = "sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads; \
     frame-ancestors 'none'; base-uri 'self'";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Manifest {
    pub name: String,
    pub description: String,
    pub published: bool,
}

/// `[a-z0-9-]`, 1 to 40 characters, not starting with `-`.
pub fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn apps_dir(workspace: &Path) -> PathBuf {
    workspace.join("apps")
}

fn read_manifest(dir: &Path) -> Option<Manifest> {
    let path = dir.join(MANIFEST);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 64 * 1024 {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The user's apps: every `<workspace>/apps/<name>/` with an `index.html`.
pub fn user_apps(workspace: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(apps_dir(workspace)) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().to_str()?.to_string();
            let dir = entry.path();
            if !valid_name(&id) || !entry.file_type().ok()?.is_dir() {
                return None;
            }
            if !std::fs::symlink_metadata(dir.join("index.html"))
                .ok()?
                .is_file()
            {
                return None;
            }
            let manifest = read_manifest(&dir).unwrap_or_default();
            Some(json!({
                "id": id,
                "name": if manifest.name.trim().is_empty() { id.clone() } else { manifest.name },
                "description": manifest.description,
                "published": manifest.published,
                "url": format!("/apps/{id}/"),
            }))
        })
        .collect();
    out.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    out
}

/// Publish or withdraw a user app (its manifest's `published`).
pub fn set_published(workspace: &Path, id: &str, published: bool) -> Result<()> {
    if !valid_name(id) {
        bail!("invalid app name `{id}`");
    }
    let dir = apps_dir(workspace).join(id);
    let meta = std::fs::symlink_metadata(&dir).with_context(|| format!("no app `{id}`"))?;
    if !meta.is_dir()
        || !std::fs::symlink_metadata(dir.join("index.html")).is_ok_and(|m| m.is_file())
    {
        bail!("`{id}` is not an app (no index.html)");
    }
    let manifest_path = dir.join(MANIFEST);
    if std::fs::symlink_metadata(&manifest_path).is_ok_and(|m| !m.is_file()) {
        bail!("{} is not a regular file", manifest_path.display());
    }
    let mut manifest = read_manifest(&dir).unwrap_or_default();
    manifest.published = published;
    // A fresh temporary file (never an existing name, so never a planted link), then rename over.
    let tmp = dir.join(format!(".app.json.{}", uuid::Uuid::new_v4()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("cannot write {}", tmp.display()))?;
    std::io::Write::write_all(
        &mut file,
        serde_json::to_string_pretty(&manifest)?.as_bytes(),
    )?;
    drop(file);
    if let Err(error) = std::fs::rename(&tmp, &manifest_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error.into());
    }
    Ok(())
}

/// The file to serve for `/apps/<id>/<path>`, when the app is published and the file is a regular
/// file inside the app's directory (no `..`, hidden files or links out).
pub fn published_file(workspace: &Path, id: &str, path: &str) -> Option<PathBuf> {
    if !valid_name(id) {
        return None;
    }
    let dir = apps_dir(workspace).join(id);
    if !read_manifest(&dir)?.published {
        return None;
    }
    let path = if path.is_empty() || path.ends_with('/') {
        format!("{path}index.html")
    } else {
        path.to_string()
    };
    let relative = Path::new(&path);
    for component in relative.components() {
        match component {
            Component::Normal(part) if !part.to_string_lossy().starts_with('.') => {}
            _ => return None,
        }
    }
    if relative == Path::new(MANIFEST) {
        return None;
    }
    let root = std::fs::canonicalize(&dir).ok()?;
    let file = std::fs::canonicalize(dir.join(relative)).ok()?;
    let meta = std::fs::metadata(&file).ok()?;
    (file.starts_with(&root) && meta.is_file() && meta.len() <= MAX_APP_FILE).then_some(file)
}

pub fn content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        Some("woff2") => "font/woff2",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// System apps as the broker lists them; `None` when this machine has no broker (not the ISO).
pub async fn system_apps(ctx: &AppsContext) -> Result<Option<Vec<Value>>> {
    if !ctx.broker_socket.exists() {
        return Ok(None);
    }
    let table = apps::run("apps", &json!({ "action": "list" }), ctx).await?;
    Ok(Some(parse_list(&table)))
}

/// Rows of `openclaw-apps list`: APP HTTPS ESTADO OPENCLAW DESCRIPCION.
fn parse_list(table: &str) -> Vec<Value> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let id = parts.next()?;
            if !apps::APPS.contains(&id) {
                return None;
            }
            let port = parts.next()?;
            let state = parts.next()?;
            let access = parts.next()?;
            let description = parts.collect::<Vec<_>>().join(" ");
            Some(json!({
                "id": id,
                "port": port.parse::<u16>().ok(),
                "active": state == "active",
                "state": state,
                "agentAccess": access == "api",
                "description": description,
            }))
        })
        .collect()
}

/// Start (and keep starting at boot) or stop a system app.
pub async fn set_system_app(ctx: &AppsContext, id: &str, enabled: bool) -> Result<String> {
    if !apps::APPS.contains(&id) {
        bail!("unknown app `{id}`");
    }
    let action = if enabled { "enable" } else { "disable" };
    apps::run("apps", &json!({ "action": action, "app": id }), ctx).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_list_rows() {
        assert!(
            valid_name("my-app2") && !valid_name("-x") && !valid_name("A") && !valid_name("a/b")
        );
        let rows = parse_list(
            "APP           HTTPS  ESTADO    OPENCLAW DESCRIPCION\n\
             searxng       -      active    api      buscador web del agente (SearXNG)\n\
             univer        8090   inactive  -        oficina (Univer: hojas y documentos)\n\
             evil          1      active    api      x\n",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "searxng");
        assert_eq!(rows[0]["active"], true);
        assert_eq!(rows[0]["agentAccess"], true);
        assert_eq!(rows[0]["port"], Value::Null);
        assert_eq!(rows[1]["port"], 8090);
        assert_eq!(
            rows[1]["description"],
            "oficina (Univer: hojas y documentos)"
        );
    }

    #[test]
    fn only_published_files_inside_the_app_are_served() {
        let ws = tempfile::tempdir().unwrap();
        let app = ws.path().join("apps/notas");
        std::fs::create_dir_all(app.join("js")).unwrap();
        std::fs::write(app.join("index.html"), "<h1>hi</h1>").unwrap();
        std::fs::write(app.join("js/main.js"), "1").unwrap();
        std::fs::write(app.join(".secret"), "x").unwrap();
        std::fs::write(ws.path().join("private.txt"), "x").unwrap();
        std::os::unix::fs::symlink(ws.path().join("private.txt"), app.join("leak.txt")).unwrap();
        std::fs::write(app.join(MANIFEST), r#"{"name":"Notas","description":"d"}"#).unwrap();

        assert!(
            published_file(ws.path(), "notas", "").is_none(),
            "not published yet"
        );
        let listed = user_apps(ws.path());
        assert_eq!(listed[0]["name"], "Notas");
        assert_eq!(listed[0]["published"], false);

        set_published(ws.path(), "notas", true).unwrap();
        assert!(published_file(ws.path(), "notas", "").is_some());
        assert!(published_file(ws.path(), "notas", "js/main.js").is_some());
        for bad in [
            "../private.txt",
            ".secret",
            "leak.txt",
            "app.json",
            "/etc/passwd",
            "js/../../x",
        ] {
            assert!(published_file(ws.path(), "notas", bad).is_none(), "{bad}");
        }
        assert!(published_file(ws.path(), "../apps", "").is_none());
        set_published(ws.path(), "notas", false).unwrap();
        assert!(published_file(ws.path(), "notas", "").is_none());
        assert!(set_published(ws.path(), "nada", true).is_err());
    }
}
