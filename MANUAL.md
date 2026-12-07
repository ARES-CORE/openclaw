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

## 12. ISO de OpenClaw (rama `ares/openclaw-iso`)

Esta rama parte del lienzo y le añade un sistema operativo arrancable. El lienzo (`ares/optimistic-edison-1g640n`)
queda sin el ISO para reutilizarlo en otros proyectos.

### Base elegida

Ubuntu 24.04 LTS (`noble`): soporte hasta 2029, kernel 6.8 con módulos extra para hardware real, `casper` para el
arranque live. El binario de OpenClaw es estático (musl), así que no depende de la libc de la distribución:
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

Variables: `SUITE`, `MIRROR`, `SECURITY_MIRROR`, `WORK`, `OUT`, `OPENCLAW_BIN`, `SOURCE_DATE_EPOCH`.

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
