# Manual de procedimientos y recursos

## 1. Qué es

Núcleo de OpenClaw reescrito en Rust desde cero, como base limpia para crecer. El proyecto TypeScript
original se retiró completo del repositorio (queda en el historial de git). Solo se conserva `LICENSE`
(MIT), que exige mantener el aviso de copyright del proyecto del que nace el fork.

## 2. Arquitectura (un dueño por responsabilidad)

| Módulo | Responsabilidad |
| --- | --- |
| `src/config.rs` | Directorio de estado, config JSON5, carga de `.env`, resolución `proveedor/modelo`, token del Gateway |
| `src/message.rs` | Tipos del transcript: `Message`, `Block` (texto, `tool_use`, `tool_result`), `Usage` |
| `src/provider.rs` | Adaptadores de modelo: Anthropic Messages y Chat Completions compatible con OpenAI |
| `src/tools.rs` | Herramientas del agente: `read`, `write`, `edit`, `ls`, `exec` con confinamiento al workspace |
| `src/store.rs` | Único escritor del estado: SQLite (WAL), sesiones y mensajes, migración por `user_version` |
| `src/agent.rs` | Bucle del agente: modelo → herramientas → modelo; serializa turnos por sesión |
| `src/gateway.rs` | Gateway: WebSocket protocolo v4 y HTTP (`/health`, `/v1/chat/completions`, `/v1/models`) |
| `src/doctor.rs` | Diagnóstico de solo lectura con el siguiente paso para cada problema |
| `src/main.rs` | CLI `openclaw` |

Dependencias (todas fijadas en `Cargo.lock`): tokio, axum, reqwest (rustls con aws-lc-rs, intercambio de
claves post-cuántico), serde/serde_json, json5, rusqlite (SQLite embebido), clap, uuid, subtle,
futures-util, tracing, anyhow. Rust mínimo verificado: 1.89 (`rust-version`).

## 3. Archivos de estado

Por defecto `~/.openclaw` (cambiar con `OPENCLAW_STATE_DIR`; config con `OPENCLAW_CONFIG_PATH`):

| Archivo | Permisos | Contenido |
| --- | --- | --- |
| `openclaw.json` | normal | Configuración JSON5, sin secretos |
| `.env` | 600 | Claves de proveedores (`ANTHROPIC_API_KEY=...`); el entorno del shell tiene prioridad |
| `gateway.token` | 600 | Token compartido del Gateway (o `OPENCLAW_GATEWAY_TOKEN`) |
| `openclaw-rs.sqlite` | 600 | Sesiones y transcript |
| `workspace/` | normal | Carpeta de trabajo de las herramientas |

## 4. Comandos

```bash
openclaw config init | path | show
openclaw doctor                         # código de salida 1 si algo falla
openclaw agent -m "texto" [-s sesion] [--model proveedor/modelo] [--json]
openclaw chat [-s sesion]               # interactivo, Ctrl-D para salir
openclaw sessions list | history <clave> | reset <clave>
openclaw gateway run [--port N] [--bind IP]
openclaw gateway token
```

Registro: `OPENCLAW_LOG=debug openclaw gateway run`.

## 5. Proveedores

Formato `proveedor/modelo`. Integrados: `anthropic`, `openai`, `openrouter`, `groq`, `deepseek`,
`mistral` (clave en `<NOMBRE>_API_KEY`) y locales sin clave `ollama`, `lmstudio`. Cualquier otro servidor
compatible con OpenAI:

```json5
providers: { local: { kind: "openai", baseUrl: "http://127.0.0.1:8000/v1", apiKeyEnv: "LOCAL_API_KEY" } }
```

## 6. Gateway

- Mismo puerto para WebSocket y HTTP. Escucha en `127.0.0.1` por defecto.
- Se niega a arrancar en una IP no local con `auth.mode = "none"`.
- WebSocket: el servidor envía `connect.challenge`; el primer frame del cliente debe ser `connect`
  (`minProtocol`/`maxProtocol` que incluyan 4, `auth.token`); responde `hello-ok`. Métodos: `health`,
  `status`, `models.list`, `sessions.list`, `sessions.reset`, `chat.history`, `chat.send`
  (`sessionKey`, `message`, `idempotencyKey`). Eventos: `tick`, `agent` (herramientas), `chat`
  (`state: final | error`).
- HTTP OpenAI (`gateway.http.chatCompletions: true`): `Authorization: Bearer <token>`. Sesión estable con
  la cabecera `x-openclaw-session-key` o el campo `user`.
- Comparación de token en tiempo constante. Límite pre-handshake 64 KiB, posterior 25 MiB.

## 7. Seguridad

- Las claves nunca van en la config, argumentos ni logs; `Debug` de `ResolvedModel` las oculta.
- Herramientas de archivos confinadas al workspace, resolviendo enlaces simbólicos (`tools.confineToWorkspace`).
- `exec` corre en el workspace con tiempo límite (`tools.execTimeoutSecs`) y mata el proceso al vencer.
- Desactivar herramientas: `tools.deny: ["exec"]` (se ocultan al modelo y se rechazan si las pide).

## 8. Verificación y CI

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked   # 18 pruebas: unidades + punta a punta con modelo falso local y cliente WebSocket real
cargo build --release
```

Binario estático (sin glibc; sirve en cualquier Linux x86_64, initramfs o ISO). Requiere `musl-tools`:

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
```

`.github/workflows/ci.yml` corre en cada PR y push a `main`, con actions fijadas por SHA y permisos de
solo lectura: `check` (fmt, clippy, pruebas en Rust 1.97.0), `msrv` (pruebas en 1.89) y `static`
(binario musl, comprueba que es estático, publica el binario y su sha256 como artefacto por 14 días).

Las pruebas de punta a punta levantan un servidor de modelo falso (formatos Anthropic y OpenAI) que pide
herramientas, y verifican el archivo escrito, el transcript, el handshake, la autenticación, `chat.send`,
la idempotencia y el endpoint HTTP.

## 9. Cómo extender (lienzo en blanco)

- Nueva herramienta: agregar su `ToolSpec` en `all_specs()` y su rama en `tools::run`.
- Nuevo proveedor con API propia: nueva variante en `ProviderKind` y su adaptador en `provider.rs`.
- Nuevo método del Gateway: rama en `gateway::dispatch` y su nombre en `METHODS`.
- Nuevo canal (Telegram, Discord…): módulo que llame a `Agent::run_turn` con su clave de sesión.
- Cambio de esquema SQLite: nuevo bloque `if version < N` en `Store::init` y subir `SCHEMA_VERSION`.

## 10. Pendiente respecto al OpenClaw original

Streaming token a token, canales de mensajería, identidad de dispositivo y emparejamiento, roles `node`,
Control UI web, plugins, memoria, cron, subagentes, compactación de contexto.

## 11. Reversa

El proyecto original está en el historial. Para recuperarlo entero en otra rama:

```bash
git checkout -b original <commit-anterior-a-la-reescritura>
```

Para recuperar un archivo concreto: `git checkout <commit-anterior> -- ruta/al/archivo`.
Para quitar el estado local: borrar `~/.openclaw` (o el `OPENCLAW_STATE_DIR` usado).
