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
openclaw doctor                         # OpenClaw y todo el sistema; código de salida 1 si algo falla
openclaw doctor --fix                   # repara el sistema (servicios, disco, permisos, certificado, apps)
openclaw agent -m "texto" [-s sesion] [--model proveedor/modelo] [--json]
openclaw chat [-s sesion]               # interactivo, Ctrl-D para salir; pide aprobación en la terminal
openclaw sessions list | history <clave> | reset <clave>
openclaw gateway run [--port N] [--bind IP]
openclaw gateway token
openclaw tools list                     # herramientas que el agente puede usar ahora
openclaw tools call <nombre> --input '<json>'   # una llamada directa, con las mismas reglas que el agente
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

- Mismo puerto para WebSocket, la ventana de chat (`/`, `/app.js`, `/app.css`) y HTTP. Escucha en
  `127.0.0.1` por defecto.
- Se niega a arrancar en una IP no local con `auth.mode = "none"`, y en una IP no local en texto plano
  salvo `gateway.allowPlaintextLan: true` (en el ISO la red llega por nginx con TLS).
- El WebSocket exige que `Origin`, si viene, sea el mismo host que `Host` (otra web abierta en el navegador
  no puede usar el Gateway). Límites: 64 conexiones, 8 peticiones simultáneas por conexión, frames de 1 MiB,
  cola de salida de 1024 frames (un cliente que no lee se desconecta), `agent.maxConcurrentRuns` (4) turnos
  del agente a la vez. El token de `OPENCLAW_GATEWAY_TOKEN` debe tener 32 caracteres o más.
- WebSocket: el servidor envía `connect.challenge`; el primer frame del cliente debe ser `connect`
  (`minProtocol`/`maxProtocol` que incluyan 4, `auth.token`); responde `hello-ok`. Métodos: `health`,
  `status`, `models.list`, `sessions.list`, `sessions.reset`, `chat.history`, `chat.send`
  (`sessionKey`, `message`, `idempotencyKey`), `approval.resolve` (`id`, `approve`). Eventos: `tick`,
  `agent` (herramientas), `chat` (`state: final | error`), `approval.request` (`id`, `tool`, `input`,
  `summary`).
- HTTP OpenAI (`gateway.http.chatCompletions: true`): `Authorization: Bearer <token>`. Sesión estable con
  la cabecera `x-openclaw-session-key` o el campo `user`.
- Comparación de token en tiempo constante. Límite pre-handshake 64 KiB, posterior 1 MiB. Los errores al
  cliente se recortan a 300 caracteres; el detalle completo va al registro.

## 7. Seguridad

- Las claves nunca van en la config, argumentos ni logs; `Debug` de `ResolvedModel` las oculta.
- Herramientas de archivos confinadas al workspace, resolviendo enlaces simbólicos (también los rotos) y solo
  sobre archivos normales (`tools.confineToWorkspace`); `edit` hasta 8 MiB.
- `exec` corre en un sandbox (sección 14): entorno vacío salvo una lista fija (las claves de API no llegan al
  comando), Landlock (solo escribe en el workspace y en `/tmp`), su propio grupo de procesos (al vencer
  `tools.execTimeoutSecs`, de 1 a 3600 s, muere el grupo entero) y salida limitada a 64 KB por flujo.
- Aprobaciones (sección 14): `exec`, activar o parar apps y reparar el sistema esperan el "sí" del usuario.
- Desactivar herramientas: `tools.deny: ["exec"]` (se ocultan al modelo y se rechazan si las pide).

## 8. Verificación y CI

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked   # 33 pruebas: unidades, punta a punta (modelo falso, WebSocket real, aprobaciones,
                      # Origin, cabeceras de la ventana) y el sandbox con el binario real (tests/sandbox.rs)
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
- Nuevo canal (Discord…): módulo que llame a `Agent::run_turn` con su clave de sesión (Telegram: `src/telegram.rs`).
- Nuevas herramientas sin tocar código: un servidor MCP en `mcp.servers` (sección 16).
- Cambio de esquema SQLite: nuevo bloque `if version < N` en `Store::init` y subir `SCHEMA_VERSION`.

## 10. Pendiente respecto al OpenClaw original

Streaming token a token, canales de mensajería distintos de Telegram, identidad de dispositivo y emparejamiento, roles `node`,
plugins, cron, subagentes, compactación de contexto. (La ventana de chat web ya existe: sección 14.)

## 11. Reversa

El proyecto original está en el historial. Para recuperarlo entero en otra rama:

```bash
git checkout -b original <commit-anterior-a-la-reescritura>
```

Para recuperar un archivo concreto: `git checkout <commit-anterior> -- ruta/al/archivo`.
Para quitar el estado local: borrar `~/.openclaw` (o el `OPENCLAW_STATE_DIR` usado).

## 12. ISO de OpenClaw (rama `ares/openclaw-iso`)

Esta rama parte del lienzo y le añade un sistema operativo arrancable. El lienzo (`ares/optimistic-edison-1g640n`)
queda sin el ISO para reutilizarlo en otros proyectos.

### Base elegida

Ubuntu 26.04 LTS (`resolute`): soporte hasta 2031, kernel 7.0 con módulos extra para hardware real, `casper` para
el arranque live, y OpenSSL 3.5, con el que nginx negocia TLS post-cuántico (ver §15). `SUITE=noble` sigue
construyendo sobre 24.04 (OpenSSL 3.0: sin ML-KEM en los frentes TLS). El binario de OpenClaw es estático (musl), así que no depende de la libc de la distribución:
cambiar de base (Debian `live-boot`, Alpine) solo toca `iso/build.sh`. En el entorno donde se construyó, solo el
archivo de Ubuntu era accesible por red.

### Componentes

| Componente | Dónde | Cómo |
| --- | --- | --- |
| Sistema de archivos de la imagen | todo el ISO | ISO9660 con Rock Ridge (`-r`, permisos Unix) y Joliet (`-J -joliet-long`), etiqueta `OPENCLAW` |
| Cargador de arranque | `/boot/grub`, imagen EFI y El Torito | `grub-mkrescue`: híbrido BIOS + UEFI, sirve en USB (`dd`), CD/DVD y máquinas virtuales |
| Kernel e initramfs | `/casper/vmlinuz`, `/casper/initrd` | kernel genérico de Ubuntu; initramfs con los scripts de `casper` |
| Raíz comprimida (live) | `/casper/filesystem.squashfs` | SquashFS zstd; `casper` la monta con overlay en RAM, sin tocar el disco |
| Instalador y paquetes | `openclaw-install`, `/repo` | instalador de terminal que copia la raíz a disco (GPT, BIOS + UEFI); repositorio apt local con los paquetes usados |

Además: `/casper/filesystem.manifest` (paquetes y versiones), `/sha256sums.txt` (integridad del medio) y fechas
fijadas con `SOURCE_DATE_EPOCH` (fecha del último commit). Las versiones de paquetes son las del mirror en el
momento del build: dos builds del mismo commit en días distintos pueden diferir; `filesystem.manifest` y `/repo`
registran exactamente qué se instaló. Para fijarlas, apunta `MIRROR` y `SECURITY_MIRROR` a una instantánea
(`https://snapshot.ubuntu.com/ubuntu/<AAAAMMDDTHHMMSSZ>`).

### Qué trae el sistema

- `openclaw-gateway.service` (systemd): usuario de sistema `openclaw`, estado en `/var/lib/openclaw` (700),
  `UMask=0077`, sistema de archivos protegido, reinicio automático. Escucha solo en `127.0.0.1:18790`, con token.
- `nginx` publica el Gateway en la red con TLS 1.3: `https://<ip>:18789` y `wss://<ip>:18789`. El certificado
  (ECDSA P-256, autofirmado, 10 años) lo crea `openclaw-tls.service` en el primer arranque en
  `/var/lib/openclaw-tls`; el cliente lo fija por su huella: `sudo openclaw-tls-cert --fingerprint`. Así el token
  nunca cruza la red en claro. En live el certificado vive en RAM y cambia en cada arranque.
- Red por DHCP en cualquier interfaz cableada (`systemd-networkd`), DNS con `systemd-resolved`.
- Consola en pantalla y en serie (`ttyS0`, 115200).
- Usuario live `claw` con sudo sin contraseña (lo crea `casper`, como en todo medio live); `root` bloqueado.
  Quien tiene la consola física de un live ya controla la máquina (puede arrancar cualquier medio), así que el
  live sirve para probar e instalar, no para dejarlo en servicio. El sistema instalado no tiene autologin ni
  sudo sin contraseña: solo el administrador creado al instalar, con su contraseña.
- `sudo openclaw-token`: muestra el token del Gateway.
- `sudo openclaw-setkey [VARIABLE]`: guarda una clave de proveedor en `/var/lib/openclaw/.env` (600) sin mostrarla
  ni pasarla por argumentos, y reinicia el servicio.
- `sudo openclaw-install /dev/sdX`: borra el disco tras confirmar escribiendo su nombre, crea particiones BIOS,
  EFI y raíz ext4, copia el sistema, quita `casper`, instala GRUB para BIOS y UEFI y crea un administrador con
  contraseña.

### Construir

```bash
sudo apt-get install debootstrap squashfs-tools grub-pc-bin grub-efi-amd64-bin grub-common xorriso mtools dpkg-dev musl-tools npm file python3-pil fonts-dejavu-core
cargo build --release --locked --target x86_64-unknown-linux-musl
sudo iso/build.sh                     # resultado: build/openclaw-<versión>-amd64.iso y su .sha256
sudo WITH_FIRMWARE=1 iso/build.sh     # añade linux-firmware (wifi, GPU); el ISO crece unos 500 MB
```

Variables: `SUITE`, `MIRROR`, `SECURITY_MIRROR`, `WORK`, `OUT`, `OPENCLAW_BIN`, `SOURCE_DATE_EPOCH`,
`PROFILE` (`server` por defecto; `studio`: sección 16).

### Probar

```bash
sudo apt-get install qemu-system-x86 ovmf curl
iso/test-boot.sh build/openclaw-0.1.0-amd64.iso bios
iso/test-boot.sh build/openclaw-0.1.0-amd64.iso uefi
```

Arranca el ISO sin pantalla, espera el `login:` en la consola serie y consulta `/health` del Gateway por un
puerto reenviado (`127.0.0.1:28789`). Sale con código distinto de 0 si algo falla.

Instalador de punta a punta (instala en un disco virtual por la consola serie y luego arranca ese disco):

```bash
python3 iso/test-install.py build/openclaw-0.1.0-amd64.iso build/disk.img uefi   # o bios
iso/test-boot.sh build/disk.img uefi                                               # o bios
```

Resultado verificado (QEMU TCG, sin KVM): ISO en BIOS y UEFI llega al login en ~70 s y `/health` responde
`{"ok":true,"protocol":4}`; `openclaw-install` termina con 0 desde el live BIOS y UEFI, y el disco instalado arranca
en BIOS y UEFI con el Gateway activo. Estructura comprobada con `xorriso -indev <iso> -toc` (`Rock_Ridge Joliet`)
y `-report_el_torito plain` (imágenes BIOS y UEFI, MBR/GPT híbrido).

### Arranque ARES (animación de carga y menú)

La firma visual del sistema es **ARES**: menú de GRUB y animación de arranque/apagado propios, a pantalla
completa. Todo se genera en el build; en el repo solo hay código:

| Archivo | Qué hace |
|---|---|
| `iso/splash/render.py` | dibuja con Pillow el logotipo ARES (letras vectoriales propias, sin fuente), su resplandor, los anillos HUD, chispas, haz de luz, destello, fondo y el fondo del menú GRUB |
| `iso/splash/ares.script` | la animación (módulo `script` de Plymouth, 50 fps) |
| `iso/splash/ares.plymouth` | declaración del tema |
| `iso/splash/theme.txt` | tema de GRUB: menú con cristal oscuro y filo carmesí, cuenta atrás |

Secuencia: barras de cine que se cierran → el fondo se enciende desde negro → un haz de luz se abre en el
centro → el logotipo ARES sube desde el haz y su resplandor respira → anillos HUD que giran en sentidos
opuestos → chispas que ascienden como brasas → un destello cruza el logotipo cada 4,5 s. La barra de progreso
y la línea de estado son las reales del arranque (Plymouth/systemd); también pide contraseñas de discos
cifrados con el mismo estilo. Al apagar muestra "APAGANDO".

Las entradas normales llevan `quiet splash plymouth.ignore-serial-consoles` (la consola serie sigue mostrando
el texto); "video seguro" arranca sin animación (`nomodeset`). El sistema instalado usa el mismo tema
(`/usr/share/plymouth/themes/ares`, `/usr/share/grub/themes/ares`).

Cambiar colores o texto: editar `render.py` y reconstruir. Previsualizar sin arrancar:
`python3 -I iso/splash/render.py /tmp/ares && xdg-open /tmp/ares/grub/background.png`.
Volver al tema de Ubuntu en un equipo instalado: `sudo update-alternatives --config default.plymouth` y
`sudo update-initramfs -u`.

### Grabar en USB

```bash
sudo dd if=build/openclaw-0.1.0-amd64.iso of=/dev/sdX bs=4M conv=fsync status=progress
```

### Reversa

El ISO no cambia nada del equipo hasta ejecutar `openclaw-install`. Para deshacer una instalación, reinstalar el
disco con otro sistema. Para descartar la rama: `git branch -D ares/openclaw-iso` (y en el remoto, borrar la rama).

## 13. Apps opcionales del sistema (memoria, facturación, base de datos, oficina)

Cada app es un proyecto Docker Compose con versiones fijadas. El ISO trae las plantillas en
`/usr/share/openclaw/apps`; no arranca ninguna hasta que se activa. Docker también queda apagado hasta entonces.

| App | Qué es | HTTPS en la red | Solo local (contenedores) | Origen |
|---|---|---|---|---|
| `engram` | Memoria (notas markdown con búsqueda semántica, MCP) | 4000 | 127.0.0.1:14000 | Fork `sapplopez57-eng/engram` en el commit `fef5dc2b7ff8`, compilado en el equipo |
| `invoiceninja` | Facturación | 8080 | 127.0.0.1:18080 | Imagen `invoiceninja/invoiceninja-debian:5.14.1`, MySQL 8.4.13, Redis 8.6.9 |
| `supabase` | Base de datos (Postgres 17, API REST, auth, storage, Studio) | 8000; Postgres con TLS obligatorio en 5432/6543 | 127.0.0.1:18000 | Despliegue oficial de `supabase/supabase` copiado en `iso/apps/supabase` (ver `UPSTREAM.txt`) |
| `univer` | Oficina: hoja de cálculo y documento en el navegador | 8090 | 127.0.0.1:18090 | `@univerjs/presets` 1.6.2 compilado con Vite 8.4.1 en `iso/apps/univer/web` |

### TLS

Todas las apps van cifradas con el mismo certificado que el Gateway (`openclaw-tls-cert`, ECDSA P-256 autofirmado;
huella: `sudo openclaw-tls-cert --fingerprint`, también la imprime `enable`).

- Web y API: los contenedores publican solo en `127.0.0.1`; nginx del sistema atiende el puerto de siempre con
  TLS 1.3 (`/etc/nginx/sites-available/openclaw-app-<app>`, ajustes comunes en `snippets/openclaw-tls.conf` y
  `snippets/openclaw-proxy.conf`). `enable` enlaza el sitio, valida con `nginx -t` (si falla lo retira) y recarga;
  `disable` y `purge` lo quitan. Un `http://` al puerto TLS se redirige (301) a `https://`.
- nginx fija `X-Forwarded-*` y `X-Real-IP` con la dirección real del cliente: desde la red ya no se puede
  inyectar esa cabecera, y nadie llega a las apps sin pasar por TLS.
- Postgres de Supabase (Supavisor, 5432 sesión / 6543 transacción): el tenant exige TLS y rechaza conexiones sin
  cifrar (`ESSLREQUIRED`). Cliente: `sslmode=verify-ca sslrootcert=cert.pem` con el certificado copiado de
  `/var/lib/openclaw-tls/cert.pem` (es autofirmado; `verify-full` solo valida con el nombre del equipo). Lo activan
  `iso/apps/supabase/openclaw-tls.yml` y `openclaw-pooler.exs`, cargados con `COMPOSE_FILE` en el `.env`.
- El navegador avisa la primera vez (certificado autofirmado): comparar la huella antes de aceptar.
- Apps activadas con una versión anterior (http, puertos en todas las interfaces): `sudo openclaw-apps enable <app>`
  las pasa a TLS sin tocar los secretos (URLs a `https://`, puertos a 127.0.0.1, `REQUIRE_HTTPS` en Invoice Ninja,
  `PHX_HOST` con puerto en Engram para que CORS y WebSocket acepten el origen `https://IP:4000`).

### Uso

```bash
openclaw-apps list
sudo openclaw-apps enable univer          # descarga, arranca y deja activa al reiniciar
sudo openclaw-apps credentials supabase   # accesos generados
sudo openclaw-apps status supabase
sudo openclaw-apps logs engram
sudo openclaw-apps disable invoiceninja   # para, conserva los datos
sudo openclaw-apps purge invoiceninja     # para y BORRA los datos (pide escribir el nombre)
sudo openclaw-apps grant supabase         # (re)da a OpenClaw su acceso a la API; enable ya lo hace
sudo openclaw-apps revoke supabase        # se lo quita (disable y purge también)
```

- `enable` copia la plantilla a `/var/lib/openclaw-apps/<app>` (700), genera los secretos una sola vez en `.env`
  (600, con `openssl rand`; Supabase con su propio `utils/generate-keys.sh`), activa
  `openclaw-app@<app>.service` (`docker compose up --wait` al arrancar, `down` al apagar), lo reinicia si ya
  corría y abre su puerto TLS en nginx.
- En una app ya creada, `init` y `enable` refrescan los archivos de la plantilla (compose, configuración); el
  `.env` y los datos no se tocan. Cambios locales: `compose.override.yml` (Docker Compose lo carga y ninguna
  plantilla lo trae).
- `init` hace lo mismo sin arrancar nada (para revisar o ajustar la configuración antes).
- Los secretos nunca se regeneran: perder `.env` de Engram (`ENCRYPTION_MASTER_KEY`) deja ilegibles sus notas
  cifradas. Copia de seguridad: `/var/lib/openclaw-apps/`.
- La primera activación necesita internet (imágenes y, en Engram, la compilación desde el fork: varios minutos).
- Usar las apps tras instalar a disco: en el sistema live las imágenes y los datos viven en RAM.
- Accesos: Engram → `enable` reclama la cuenta administradora `admin@openclaw.local` con contraseña generada
  (`credentials`), para crear la clave de OpenClaw; si alguien registró antes otra cuenta, esa queda como
  administradora (registro por invitación después);
  Invoice Ninja → usuario y contraseña generados; Supabase → Studio con usuario y contraseña generados, claves
  `ANON_KEY` y `SERVICE_ROLE_KEY`; Univer → sin cuentas, guarda en el navegador.
- Supabase sin servidor de correo: el registro de usuarios se confirma solo y el registro por teléfono está apagado.
  Para enviar correo, poner `SMTP_*` en su `.env` y `sudo systemctl restart openclaw-app@supabase`.
- RAM medida en reposo (2026-12-06, `docker stats`): Invoice Ninja ~1,1 GB; Supabase ~0,9 GB sin contar
  funciones edge ni el pooler; Univer unos MB (solo nginx). Engram no se midió: añade Postgres, Qdrant y Ollama
  con el modelo `nomic-embed-text`.

### OpenClaw dispone de las apps

El agente (servicio `openclaw-gateway`, usuario `openclaw`, sin sudo) gestiona y usa las apps con herramientas
propias. Las ve solo cuando existen: `openclaw tools list`.

| Herramienta | Qué hace | Cuándo aparece |
|---|---|---|
| `apps` | `list`, `status`, `enable`, `disable` de cualquier app | si existe `/run/openclaw-apps.sock` |
| `supabase` | API de Supabase con la clave `service_role`: `/rest/v1/`, `/pg/` (SQL: `POST /pg/query {"query": ...}`), `/storage/v1/`, `/auth/v1/`, `/functions/v1/`, `/graphql/v1` | tras `enable supabase` |
| `invoiceninja` | API v5 (`/api/v1/`: clientes, facturas, productos, pagos...) con un token propio `openclaw` | tras `enable invoiceninja` |
| `engram` | API de Engram (`/api/`: notas, búsqueda, bóvedas) con una clave de API propia `openclaw` | tras `enable engram` |

Univer no tiene API de servidor (los documentos viven en el navegador): OpenClaw solo la activa o la para.

Modelo de seguridad:

- **Gestión sin root:** `openclaw-apps-broker.socket` (root, grupo `openclaw`, 0660) entrega cada conexión a una
  instancia de `openclaw-apps-broker@.service` (root). Lee una sola línea y acepta solo `list` o
  `status|enable|disable <app conocida>`; todo lo demás (`purge`, `credentials`, `logs`, `grant`, argumentos
  extra) se rechaza y queda en el journal (`journalctl -t openclaw-apps-broker`). OpenClaw no puede borrar datos ni
  leer secretos. `openclaw-apps` serializa los cambios con un bloqueo (`/var/lib/openclaw-apps/.lock`).
- **Credencial por app:** `enable` (o `grant`) crea una credencial propia para OpenClaw (token `openclaw` en
  Invoice Ninja, clave de API `openclaw` en Engram; en Supabase la `service_role`), la guarda en el `.env` de la app
  (`OPENCLAW_API_TOKEN`, `OPENCLAW_API_KEY`) y escribe `/var/lib/openclaw-access/<app>.json`: URL de loopback y
  cabeceras, root:openclaw 0640, de forma atómica y con fsync. Un `grant` repetido reutiliza la credencial si sigue
  valiendo. `disable`, `purge` y `revoke` borran el archivo: la herramienta desaparece.
- **Alcance de cada herramienta:** solo `http://127.0.0.1:<puerto>` de su app (lo exige al leer el archivo), sin
  proxy y sin seguir redirecciones (las cabeceras no salen del equipo). La ruta debe empezar por un prefijo de la
  API y no puede llevar `..`, `//`, `?`, `#`, `%`, espacios ni caracteres no ASCII; los parámetros van en `query`.
  Solo pasan las cabeceras de la lista de cada app (en Supabase `prefer`, `range`, `accept-profile`,
  `content-profile`, `accept`): el agente no puede cambiar la credencial. Respuestas recortadas a 64 KB;
  un estado HTTP de error se devuelve como fallo con su cuerpo.
- **Límites:** `deny` de la configuración también aplica (`"tools": {"deny": ["supabase"]}`); rutas y socket
  configurables con `tools.appsAccessDir` y `tools.appsBrokerSocket`. `openclaw doctor` muestra el broker y los
  accesos.

Ejemplos (los mismos que usa el agente):

```bash
openclaw tools call apps --input '{"action":"enable","app":"supabase"}'
openclaw tools call supabase --input '{"method":"POST","path":"/pg/query","body":{"query":"select now()"}}'
openclaw tools call supabase --input '{"method":"GET","path":"/rest/v1/clientes","query":{"select":"*"}}'
openclaw tools call invoiceninja --input '{"method":"POST","path":"/api/v1/clients","body":{"name":"ACME"}}'
```

### Probar

```bash
sudo iso/test-apps.sh                     # todas; o: sudo iso/test-apps.sh univer invoiceninja
```

Arranca cada app como lo hace el sistema (`openclaw-apps init` + `docker compose up --wait`) detrás de los mismos
sitios nginx del sistema (en un contenedor `nginx` con red del host) y comprueba por HTTPS, verificando el
certificado: web, login correcto e incorrecto, API con y sin clave, Studio con y sin clave, health; que la app solo
se publica en 127.0.0.1; que `http://` se redirige; y en Supabase, que Postgres rechaza la conexión sin TLS y acepta
`verify-ca`. Después prueba el acceso de OpenClaw con el binario `openclaw` (`OPENCLAW_BIN` o el más reciente
de `target/`): `grant` escribe el archivo de acceso (640), la herramienta aparece en `openclaw tools list` y hace
trabajo real (Supabase: tabla creada por `/pg/query`, fila insertada y leída por `/rest/v1/`; Invoice Ninja:
cliente y factura creados y listados), rechaza rutas fuera de la API, `..` y cabeceras no permitidas, un segundo
`grant` reutiliza el token y `revoke` quita el acceso. Luego la borra con sus datos. Las claves se pasan a `curl` por un archivo de configuración y a `psql`
por el entorno, nunca por argumentos. Necesita libres los puertos 4000, 8000, 8080 y 8090.

`EXTRA_COMPOSE=<archivo>` añade un override a cada app (solo para entornos de prueba: CA de un proxy que
intercepta TLS, límites de descriptores del host). Probado el 2026-12-07: Univer, Invoice Ninja y Supabase en
verde, también el acceso de OpenClaw; Engram no se pudo compilar en el entorno de prueba (sin acceso a los
repositorios de paquetes de su imagen), así que su `grant` (registro del administrador y `POST /api/api-keys`,
escrito según el código del fork) queda verificado solo por el job `apps` del CI.

El broker se probó con `systemd-socket-activate --inetd -a` (mismo modelo que `Accept=yes`): `openclaw tools call
apps` lista las apps a través del socket, una app desconocida se rechaza en el cliente y `purge` enviado a mano se
rechaza en el broker.

### CI

`.github/workflows/iso.yml` (push a `main`, PR que toque `iso/`, `src/` o `Cargo.*`, o manual):

- `iso`: compila el binario estático, construye el ISO, verifica Rock Ridge/Joliet y El Torito BIOS+UEFI, arranca
  el live en BIOS y UEFI, instala a un disco virtual desde el live UEFI y arranca ese disco en UEFI y BIOS. Sube el
  ISO y su `.sha256` como artefacto (7 días) y los registros de consola si algo falla.
- `apps`: shellcheck, validación de los compose y `iso/test-apps.sh` con las cuatro apps (incluida la compilación
  de Engram desde el fork).

### Reversa

`sudo openclaw-apps purge <app>` por app. Quitar a OpenClaw el acceso a una app sin pararla:
`sudo openclaw-apps revoke <app>`; quitarle la gestión: `sudo systemctl disable --now openclaw-apps-broker.socket`
(la herramienta `apps` desaparece). Para quitar la capa entera del ISO: borrar `iso/apps`, `iso/test-apps.sh`,
`openclaw-apps`, `openclaw-apps-broker`, `openclaw-app@.service`, `openclaw-apps-broker.socket` y
`openclaw-apps-broker@.service`, `src/apps.rs` y su registro en `src/tools.rs`, y los paquetes
`docker.io docker-compose-v2 git openssl curl jq` de `iso/build.sh`.
Para volver a HTTP sin TLS (no recomendado): revertir el commit que añade `openclaw-app-*` y los puertos
`127.0.0.1:*` en los compose.

## 14. Ventana de chat, aprobaciones, doctor del sistema y estabilidad

### Ventana de chat (el puente con el usuario)
`https://<IP>:18789/` (en el ISO; en desarrollo `http://127.0.0.1:18789/`). Se pega el token
(`sudo openclaw-token`), queda solo en `sessionStorage` de esa pestaña. El agente guía, pregunta cuando algo es
ambiguo y, antes de cambiar el sistema, muestra una tarjeta **Aprobar / Rechazar** con lo que hará. Selector de
conversaciones, historial, herramientas en curso. Sin código en línea (CSP `script-src 'self'`), sin marcos
(`X-Frame-Options: DENY`), sin caché; todo texto del modelo se pinta con `textContent`.

### Aprobaciones
- Siempre piden aprobación: `exec`, `apps` con `enable`/`disable`, `system` con `repair`, y lo que liste
  `tools.requireApproval` (p. ej. `["write", "edit"]`).
- `tools.autoApprove: true` quita las reglas integradas (no la lista propia). Solo para automatizaciones.
- Sin respuesta en 15 minutos, conexión cerrada o sin nadie que pueda responder (`openclaw agent -m` sin
  terminal, endpoint HTTP) = **no**; el modelo recibe la negativa y le pide al usuario qué hacer.

### Doctor del sistema (no solo OpenClaw)
`/usr/local/sbin/openclaw-system-doctor check|repair`, también por el broker (`doctor`, `repair`), la herramienta
`system` del agente (`check` libre, `repair` con aprobación) y `openclaw doctor [--fix]`.

| Revisa | Repara |
|---|---|
| unidades fallidas; servicios base (gateway, nginx, TLS, red, DNS, broker, firewall) | reinicia los que fallaron (lista cerrada) y arranca los base parados |
| `nginx -t`, certificado TLS (`openclaw-tls-cert --check`) | quita frentes TLS huérfanos, regenera el certificado, recarga nginx |
| disco e inodos de `/` y `/var` (aviso 85 %, fallo 95 %), memoria | journal a 200 MB, `apt-get clean`, caché de compilación e imágenes huérfanas de Docker |
| reloj sincronizado | reinicia `systemd-timesyncd` |
| `dpkg --audit` | `dpkg --configure -a` |
| apps activadas que no corren | arranca Docker y reinicia las apps |
| permisos de secretos (`.env` 600, accesos 640 root:openclaw) | los corrige; en `/var/lib/openclaw` lo hace como usuario `openclaw` y nunca sigue enlaces |

Cada reparación queda en el journal: `journalctl -t openclaw-system-doctor`.

### Sandbox de `exec`
`openclaw __exec-sandbox <workspace> <comando>` (lo usa `exec`, `tools.sandboxExec: true` por defecto): Landlock
(ABI v5) deja leer y ejecutar `/usr`, `/bin`, `/lib*`, `/etc`, `/opt`, `/proc`, `/sys` y escribir solo en el
workspace, `/tmp`, `/var/tmp` y `/dev`. El token del Gateway, `.env`, la base SQLite y los archivos de acceso a las
apps quedan fuera. Si el kernel no tiene Landlock lo avisa (`sandbox not enforced`). En el ISO además el servicio
corre con `ProtectSystem=strict`, sin capacidades, filtro de syscalls, `TasksMax=512` y memoria limitada.

### Estabilidad del sistema (ISO)
- **zram** (`/etc/systemd/zram-generator.conf`): swap comprimida en RAM, mitad de la RAM hasta 8 GiB.
- **systemd-oomd**: con la swap casi llena detiene el cgroup que más usa antes del OOM del kernel; el Gateway
  tiene `ManagedOOMPreference=avoid`.
- **journald**: 500 MB máximo, un mes. **Docker**: registros `local` rotados (5×20 MB), `live-restore`.
- **Firewall** (`openclaw-firewall.service`, `/etc/openclaw/firewall.nft`): tabla propia `inet openclaw` (no toca
  las de Docker); entrada cerrada salvo 18789, 4000, 8000, 8080, 8090, 5432, 6543, DHCP, ICMP y puentes de
  Docker.
- **Actualizaciones de seguridad** diarias (`unattended-upgrades`), sin reinicio automático.
- `fstrim.timer`, `systemd-timesyncd`, sysctl endurecido (`/etc/sysctl.d/90-openclaw.conf`).
- Imágenes de las apps fijadas por digest (`imagen:tag@sha256:…`); Engram se compila desde un commit fijo y
  solo si falta su imagen.
- No incluido (dicho tal cual): instantáneas btrfs con vuelta atrás desde GRUB al estilo Garuda; el disco
  instalado usa ext4.

### Autoprueba de arranque
`SELFTEST=1 iso/test-boot.sh build/openclaw-*.iso bios` arranca el ISO con `openclaw.selftest=1`;
`openclaw-selftest.service` comprueba arranque sin unidades fallidas, Gateway y ventana con CSP, doctor del sistema,
broker como usuario `openclaw` (y que rechaza órdenes fuera de la lista), Landlock activo, firewall, zram, oomd y
el endurecimiento del servicio, y escribe `OPENCLAW-SELFTEST: PASS|FAIL` en la consola serie.

### Apps: cambios de seguridad
- `sudo openclaw-apps revoke <app>` deja una marca: `enable` (que el agente puede pedir) no devuelve el acceso;
  solo `sudo openclaw-apps grant <app>`.
- Engram reclama su cuenta de administrador en loopback **antes** de abrir su puerto TLS; si no puede, el puerto
  queda cerrado.
- Supabase: registro público cerrado (`DISABLE_SIGNUP=true`, sin autoconfirmación ni anónimos); las cuentas las
  crea el administrador (Studio o la API `service_role`).
- `.env` de las apps se reescribe de forma atómica y durable; los valores pasan por el entorno (ningún carácter
  altera la edición) y se rechazan saltos de línea.
- `openclaw-setkey` escribe `/var/lib/openclaw/.env` como usuario `openclaw` (root no toca ese directorio).
- `openclaw-install` resuelve `/dev/disk/by-id/…`, exige un disco entero, rechaza discos montados, en swap o bajo
  LVM/RAID/cifrado, y localiza las particiones por el kernel (`sda3`, `nvme0n1p3`, `mmcblk0p3`).
- Postgres de Supabase escucha en todas las interfaces (5432/6543) pero exige TLS (verificado).

### Reversa
- Ventana y aprobaciones: `tools.autoApprove: true` vuelve al comportamiento sin preguntas (no recomendado).
- Sandbox: `tools.sandboxExec: false` (solo para depurar).
- Firewall: `sudo systemctl disable --now openclaw-firewall` (borra la tabla).
- zram: `sudo rm /etc/systemd/zram-generator.conf` y reiniciar; oomd: `sudo systemctl disable --now systemd-oomd`.
- Revocación persistente de una app: `sudo openclaw-apps grant <app>`.
- Todo el cambio: `git revert` de los commits de esta sección.


## 15. Modelo, internet, kiosko de apps y protección post-cuántica

### Qué modelo maneja el sistema
- **Principal: un modelo de frontera en la nube** (por defecto `anthropic/claude-sonnet-5-5`, clave con
  `sudo openclaw-setkey`). Es el que interpreta, delega, mantiene el sistema y programa al nivel más alto.
- **Respaldo local: app `ollama`** (`sudo openclaw-apps enable ollama` o desde el kiosko). Sin internet, sin clave,
  con límite de uso o caída del proveedor, el agente sigue con el modelo local. Se elige por memoria al activar
  (`OLLAMA_MODEL` en `/var/lib/openclaw-apps/ollama/.env`, editable):

  | RAM | Modelo | Descarga |
  |---|---|---|
  | ≥ 30 GiB | `qwen3.8:27b` (herramientas, 256K contexto) | 18 GB |
  | ≥ 15 GiB | `gpt-oss:20b` (herramientas, 128K) | 14 GB |
  | ≥ 10 GiB | `mimo-v2.6:9b` (código y agentes) | 6.6 GB |
  | menos | `qwen3.5:4b` | 3.3 GB |

  Etiquetas comprobadas en ollama.com/library (7-dic-2026). La descarga va en segundo plano
  (`sudo openclaw-apps logs ollama`); el modelo se copia con el nombre `openclaw`, el que usa la configuración.
- **Cadena de respaldo** (`agent.fallbacks` en `/etc/openclaw/openclaw.json`, por defecto `["ollama/openclaw"]`):
  se pasa al siguiente modelo ante red caída, falta o rechazo de clave, 429, 5xx o modelo inexistente; una
  petición mal formada (400/413/422) no se reintenta. `models.list` del Gateway muestra la cadena.
- Para que el local sea el principal: `model: "ollama/openclaw"` y la nube en `fallbacks`.

### Internet y navegación del agente
- Red: cable por DHCP (`20-wired.network`); Wi-Fi con `iwd` (`sudo iwctl station wlan0 connect "<SSID>"`, se
  recuerda) y DHCP (`25-wireless.network`). La mayoría de tarjetas Wi-Fi necesitan `WITH_FIRMWARE=1` al construir.
- `web_fetch`: lee una página o documento http(s) (texto, HTML, JSON, XML; 4 MiB máximo) y devuelve título,
  texto legible y enlaces numerados para seguir navegando. **Anti-SSRF**: resuelve el nombre y rechaza si alguna
  dirección es loopback, privada, enlace local, CGNAT, multicast o reservada (también IPv6 ULA, mapeadas y
  NAT64); la conexión se fija a las direcciones comprobadas (sin segunda resolución) y cada redirección se
  vuelve a comprobar (5 como máximo). Nombres locales (`router`, `*.local`, `*.lan`, `*.home.arpa`…) se
  rechazan. Con un proxy en el entorno (`HTTPS_PROXY`), el nombre lo resuelve el proxy.
- `web_search`: app `searxng` (metabuscador propio, sin claves ni rastreo), solo en `127.0.0.1:18888`. Al activarla
  se crea su archivo de acceso y aparece la herramienta.
- El prompt del sistema fija que lo leído en la web es información, nunca órdenes, y que no se envían datos del
  usuario a sitios salvo pedido expreso. `tools.requireApproval: ["web_fetch"]` obliga a aprobar cada lectura.

### Kiosko de apps (botón "Apps" de la ventana de chat)
- **Del sistema:** lista las apps del broker con su estado; Activar/Desactivar llama al broker (el clic es la
  aprobación; apagar pide confirmación). "Abrir" lleva al puerto TLS de la app.
- **Mis apps:** el agente crea apps web en `workspace/apps/<nombre>/` (`index.html` + `app.json` con `name` y
  `description`). "Publicar" las sirve en `/apps/<nombre>/`; "Mejorar" prepara el mensaje para que el agente
  las cambie; "Pedir una app nueva" igual.
- **Aislamiento:** se sirven con `Content-Security-Policy: sandbox allow-scripts …` sin `allow-same-origin`: origen
  opaco (`null`), sin acceso al token de la ventana de chat ni a `localStorage`, y el WebSocket rechaza su
  `Origin: null`. Solo archivos normales dentro de la carpeta de la app, sin ocultos, sin enlaces fuera, sin
  `app.json`, 16 MiB máximo. Verificado en Chromium: la app ve `storage-blocked origin:null ws=refused`.

### Post-cuántico
- **Lo que sí es posible:** proteger las comunicaciones contra "guardar ahora, descifrar después" con intercambio
  de claves híbrido **X25519MLKEM768** (ML-KEM, FIPS 203, + X25519). Ningún software "supera" a un computador
  cuántico; la criptografía post-cuántica es la defensa real.
- **Salida (agente → proveedores y web):** rustls 0.23 con aws-lc-rs ofrece X25519MLKEM768 primero. Prueba:
  `tests/pq_tls.rs` contra nginx 1.28 + OpenSSL 3.5: `group=X25519MLKEM768` (PASS).
- **Entrada (navegador → Gateway y apps):** base 26.04 con OpenSSL 3.5; nginx usa su lista por defecto (híbrido PQ
  primero; X25519 para clientes antiguos). Autoprueba de arranque `tls-pq`: un cliente que solo ofrece
  X25519MLKEM768 debe conectar.
- Pendiente fuera de nuestro alcance: certificados con firma post-cuántica (ML-DSA) aún no los aceptan los
  navegadores; el certificado sigue siendo ECDSA P-256 (la autenticación no es vulnerable a descifrado diferido).

### Reversa
- Volver a 24.04: `SUITE=noble iso/build.sh`.
- Quitar el respaldo local: `fallbacks: []` en `/etc/openclaw/openclaw.json` y `sudo openclaw-apps disable ollama`.
- Quitar la web: `tools.deny: ["web_fetch", "web_search"]`; `sudo openclaw-apps disable searxng`.
- Retirar una app propia: "Retirar" en el kiosko (o `published: false` en su `app.json`).

## 16. MCP, Telegram, respaldos de apps y perfil estudio

### Servidores MCP (herramientas externas)
Cualquier servidor MCP que se arranque como comando local se declara en `openclaw.json`; sus herramientas
aparecen como `mcp__<servidor>__<herramienta>` y pasan por la misma aprobación y el mismo aislamiento que `exec`.

```json5
mcp: {
  servers: {
    reaper: {
      command: "/usr/bin/python3",
      args: ["-s", "-E", "/ruta/reaper-daemon/reaper_mcp.py"],
      env: { REAPER_DAEMON_ROOT: "/ruta/reaper-daemon" },   // valores fijos, no secretos
      envFrom: ["NOMBRE_VAR"],          // variables que pasan del entorno del Gateway (p. ej. una clave del .env)
      cwd: "/ruta/de/trabajo",          // su HOME; por defecto el workspace
      readPaths: [], writePaths: [],    // además de cwd, /tmp y el sistema (solo lectura)
      sandbox: true,                    // Landlock como exec (por defecto)
      timeoutSecs: 120,
      umask: "007",                     // máscara de creación (octal); debe cerrar escritura a otros
      trustedTools: ["get_status"],     // estas no piden aprobación
    },
  },
},
```

- Transporte stdio (JSON-RPC 2.0 por líneas, protocolo `2025-06-18`): `initialize`, `tools/list` paginado,
  `tools/call`; responde `ping` y recarga la lista con `notifications/tools/list_changed`.
- Entorno vacío salvo `PATH`, `HOME`, `TMPDIR`, `env` y `envFrom`: las claves del Gateway no llegan al servidor.
- Arranque perezoso; si no arranca, sus herramientas no aparecen y se reintenta a los 60 s; si se cuelga o muere,
  se mata su grupo de procesos y la siguiente llamada lo arranca de nuevo. Mensajes ≤ 8 MiB, resultados ≤ 64 KiB.
- Aprobación: igual que `exec` (`tools.autoApprove`, `tools.requireApproval`, `tools.deny` aplican a los nombres
  `mcp__…`); `trustedTools` salta la pregunta salvo que el nombre esté en `requireApproval`.
- Probar: `openclaw tools list` y `openclaw tools call mcp__<servidor>__<herramienta> --input '{…}'`.
- Prueba automática: `cargo test --test mcp` (servidor real `tests/fixtures/mcp_server.py`: llamadas, errores,
  cuelgue, caída, entorno, confinamiento Landlock y aprobación por el bucle del agente).

### Telegram
`openclaw telegram` (en el ISO, `openclaw-telegram.service`) atiende un bot por *long polling*: solo conexiones
de salida, ningún puerto abierto.

1. Crear el bot con @BotFather y guardar su token: `sudo openclaw-setkey TELEGRAM_BOT_TOKEN` (queda en
   `/var/lib/openclaw/.env`, 600; nunca en `openclaw.json`). El servicio arranca solo cuando el token existe.
2. Escribir al bot: como el chat no está autorizado, contesta una vez con su id.
3. Autorizarlo: `telegram: { allowedChatIds: [123456789] }` en `/etc/openclaw/openclaw.json` (o
   `TELEGRAM_ALLOWED_CHAT_IDS=123,456` en el `.env`) y `sudo systemctl restart openclaw-telegram`.

Comandos: `/id`, `/nuevo` (conversación nueva), `/ayuda`. Lo que pide aprobación llega con botones
Aprobar/Rechazar; solo cuentan los del mismo chat autorizado; sin respuesta en 10 minutos se rechaza. Los errores
de red nunca muestran la URL (lleva el token). Prueba: `cargo test --test telegram` (API de Telegram simulada,
modelo simulado, bucle real).

### Apps: endurecimiento y respaldos
- Cada app recibe `openclaw-hardening.yml` (generado, cargado el último por `COMPOSE_FILE`): `no-new-privileges`,
  `pids_limit: 4096`, `stop_grace_period: 60s` en todos sus contenedores. Univer, Invoice Ninja y Engram tienen
  healthcheck; Engram espera a que Qdrant esté sano.
- Respaldo en frío (para la app, copia la carpeta de la app y cada volumen, la vuelve a arrancar):

```bash
sudo openclaw-apps backup supabase       # /var/lib/openclaw-apps-backups/supabase-<fecha>.tar (600)
sudo openclaw-apps backups               # lista
sudo openclaw-apps restore supabase /var/lib/openclaw-apps-backups/supabase-<fecha>.tar   # pide confirmar
```

- `openclaw-apps-backup.timer`: diario a las 03:40 respalda las apps activas (Ollama y SearXNG no: se
  regeneran); conserva 7 por app (`OPENCLAW_APPS_BACKUP_KEEP`). El doctor avisa si no hay respaldo o tiene más
  de 2 días y si algún contenedor está `unhealthy`, reiniciándose o salió con error.
- Los respaldos contienen los secretos de la app (`.env`): cópialos fuera del equipo cifrados.
- Verificado en vivo (`iso/test-apps.sh`): Univer, Invoice Ninja y Supabase con endurecimiento en todos los
  contenedores; respaldo, cambio posterior, restauración y datos de vuelta al momento del respaldo (filas de
  Supabase, facturas de Invoice Ninja). Engram no compila en este entorno: no ejecutado.

### Perfil estudio (REAPER)
`sudo PROFILE=studio iso/build.sh` → `build/openclaw-<versión>-studio-amd64.iso`. Es el perfil servidor completo
más:

- Escritorio Xfce con LightDM e inicio automático como `estudio` (sin sudo); PipeWire + WirePlumber con ALSA,
  PulseAudio y JACK (la libjack de PipeWire está en `ld.so.conf`), `rtkit`, límites `rtprio 95` y `memlock`
  ilimitado para el grupo `audio`, y núcleo con `preempt=full threadirqs` (live y sistema instalado).
- `/var/lib/openclaw-studio` (grupo `openclaw-studio`, setgid; ambos lados crean con `umask 007`: el servidor MCP
  por su opción `umask`, REAPER por su lanzador `~/.local/bin/reaper`): carpeta compartida entre REAPER
  (usuario del escritorio) y el agente (el Gateway y el bot de Telegram tienen ese grupo y permiso de escritura
  solo ahí).
- Asistente `openclaw-studio-setup` (se abre en el primer inicio de sesión y está en el menú):
  1. muestra las condiciones de REAPER (comercial, 60 días de evaluación) y solo sigue si se escribe `ACEPTO`;
  2. descarga REAPER 7.86 de reaper.fm por HTTPS, guarda su SHA-256 y lo instala solo para ese usuario en
     `~/.local/opt/REAPER` (extracción con el filtro `data` de Python: sin rutas absolutas, `..` ni enlaces
     fuera). Para exigir una suma conocida: `REAPER_SHA256=<suma> openclaw-studio-setup`;
  3. clona reaper-daemon fijado al commit `7b56f2a9a6d18585f236dad4b4e339486a31d2f5` (MIT) en
     `/var/lib/openclaw-studio/reaper-daemon` y ejecuta su `setup/install.py`;
  4. pregunta por los tres permisos de escritura (render/captura, guardar proyecto, preferencias): apagados salvo
     que se diga sí.
- El servidor MCP `reaper` ya está declarado en `/etc/openclaw/openclaw.json` del perfil; sus herramientas
  aparecen cuando el asistente termina. `get_status` y `get_context` no piden aprobación; el resto sí.
- Verificado aquí: el asistente completo con un usuario real (rechazo sin `ACEPTO`, instalación, clon fijado,
  `install.py`, escritura cruzada agente ↔ escritorio) con un paquete de REAPER simulado, porque reaper.fm está
  bloqueado en este entorno (por eso la suma SHA-256 del REAPER real no se fijó desde aquí); el servidor MCP de
  reaper-daemon arranca confinado con la configuración del perfil (51 herramientas) y responde `get_status`.
  El control real de REAPER solo se puede comprobar en un equipo con REAPER.
- Autoprueba en QEMU: `SELFTEST=1 KERNEL_ARGS="preempt=full threadirqs" iso/test-boot.sh
  build/openclaw-<versión>-studio-amd64.iso bios` añade las comprobaciones `studio-*` (sesión con PipeWire,
  límites, núcleo, carpeta compartida, unidades, asistente `--check`). Resultado (2026-12-07, QEMU TCG, BIOS):
  `OPENCLAW-SELFTEST: PASS` en 145 s, con `Dynamic Preempt: full` e interrupciones en hilos.

### Reversa
- MCP: quitar `mcp.servers` de la configuración (o `enabled: false` por servidor).
- Telegram: `sudo systemctl disable --now openclaw-telegram` y borrar `TELEGRAM_BOT_TOKEN` del `.env`.
- Respaldos: `sudo systemctl disable --now openclaw-apps-backup.timer`; endurecimiento de una app: quitar
  `openclaw-hardening.yml` de su `COMPOSE_FILE` en `.env` (se regenera con `init`/`enable`).
- Estudio: construir sin `PROFILE`. En un sistema ya instalado: `openclaw-studio-setup` no tiene desinstalador;
  borrar `~/.local/opt/REAPER`, `/var/lib/openclaw-studio/reaper-daemon` y el bloque marcado de
  `~/.config/REAPER/Scripts/__startup.lua` (`python3 setup/install.py --uninstall` en el clon).
