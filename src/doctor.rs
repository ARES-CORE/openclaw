//! `openclaw doctor`: read-only health checks with a next step for every problem.

use crate::config::{AuthMode, Config, Paths};
use crate::store::Store;

pub struct Check {
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

pub async fn run(paths: &Paths) -> Vec<Check> {
    let mut checks = Vec::new();
    let state_ok = paths.state_dir.is_dir();
    checks.push(Check {
        name: "state directory",
        ok: state_ok,
        detail: if state_ok {
            paths.state_dir.display().to_string()
        } else {
            format!(
                "{} is missing; run `openclaw config init`",
                paths.state_dir.display()
            )
        },
    });
    #[cfg(unix)]
    if state_ok {
        use std::os::unix::fs::PermissionsExt;
        let env_mode = std::fs::metadata(&paths.env_file)
            .ok()
            .map(|m| m.permissions().mode() & 0o777);
        if let Some(mode) = env_mode {
            checks.push(Check {
                name: ".env permissions",
                ok: mode & 0o077 == 0,
                detail: if mode & 0o077 == 0 {
                    format!("{:o}", mode)
                } else {
                    format!(
                        "{:o} is readable by others; run `chmod 600 {}`",
                        mode,
                        paths.env_file.display()
                    )
                },
            });
        }
    }
    let config = match Config::load(paths) {
        Ok(config) => {
            checks.push(Check {
                name: "config",
                ok: true,
                detail: if paths.config_file.exists() {
                    paths.config_file.display().to_string()
                } else {
                    "no config file; using defaults".to_string()
                },
            });
            Some(config)
        }
        Err(error) => {
            checks.push(Check {
                name: "config",
                ok: false,
                detail: format!("{error:#}"),
            });
            None
        }
    };
    if let Some(config) = &config {
        match config.resolve_model(&config.agent.model) {
            Ok(model) => {
                let needs_key = model.api_key_env.is_some();
                let ok = !needs_key || model.api_key.is_some();
                checks.push(Check {
                    name: "model credentials",
                    ok,
                    detail: if ok {
                        format!("{} via {}", config.agent.model, model.base_url)
                    } else {
                        format!(
                            "{} needs {}; add it to {} (mode 600) or the shell",
                            config.agent.model,
                            model.api_key_env.unwrap_or_default(),
                            paths.env_file.display()
                        )
                    },
                });
            }
            Err(error) => checks.push(Check {
                name: "model",
                ok: false,
                detail: format!("{error:#}"),
            }),
        }
        let token_ok = config.gateway.auth.mode == AuthMode::None
            || std::env::var("OPENCLAW_GATEWAY_TOKEN").is_ok()
            || paths.gateway_token_file.exists();
        checks.push(Check {
            name: "gateway auth",
            ok: true,
            detail: match (config.gateway.auth.mode, token_ok) {
                (AuthMode::None, _) => "auth disabled (loopback only)".to_string(),
                (_, true) => "token configured".to_string(),
                (_, false) => "token will be generated on first `openclaw gateway run`".to_string(),
            },
        });
        // Informational: apps are optional, so their absence is not a problem.
        checks.push(Check {
            name: "apps",
            ok: true,
            detail: crate::apps::summary(&crate::apps::AppsContext::from_config(&config.tools)),
        });
    }
    if paths.database.exists() {
        let result = match Store::open(&paths.database) {
            Ok(store) => store.integrity_check().await.map_err(|e| format!("{e:#}")),
            Err(error) => Err(format!("{error:#}")),
        };
        checks.push(match result {
            Ok(status) => Check {
                name: "database",
                ok: status == "ok",
                detail: status,
            },
            Err(error) => Check {
                name: "database",
                ok: false,
                detail: error,
            },
        });
    }
    checks
}
