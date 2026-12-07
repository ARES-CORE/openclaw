#!/bin/bash
# Start each optional app the way the installed system does (openclaw-apps init + docker compose up)
# behind the system's TLS fronts (the same nginx sites and snippets, in an nginx container on the host
# network), check it answers over HTTPS with the certificate verified, that its containers are reachable
# only on 127.0.0.1 and that plain HTTP is redirected, then remove it with its data.
# Needs root, Docker and Docker Compose; the TLS ports (4000, 8000, 8080, 8090) must be free.
#
#   sudo iso/test-apps.sh                  all apps
#   sudo iso/test-apps.sh univer engram    some apps
#
# Then OpenClaw's own access: openclaw-apps grant writes the access file, and the openclaw binary's app tools
# (`openclaw tools call`) do real work through it (SQL and REST rows in Supabase, a client and an invoice in
# Invoice Ninja) and are refused outside the app's API.
#
# EXTRA_COMPOSE=<file> adds a compose override to every app (for registry mirrors in restricted networks).
# OPENCLAW_BIN=<path> is the openclaw binary to test (default: the newest of target/release and target/debug).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
apps=("$@")
[ ${#apps[@]} -gt 0 ] || apps=(univer invoiceninja supabase engram)

work=$(mktemp -d)
export OPENCLAW_APPS_TEMPLATES=$work/templates OPENCLAW_APPS_STATE=$work/state OPENCLAW_TLS_DIR=$work/tls
export OPENCLAW_ACCESS_DIR=$work/access OPENCLAW_ACCESS_GROUP=root OPENCLAW_APPS_BACKUPS=$work/backups
# Default: the most recently built of target/release and target/debug.
openclaw_bin=${OPENCLAW_BIN:-}
if [ -z "$openclaw_bin" ]; then
  for candidate in "$here"/../target/{release,debug}/openclaw; do
    if [ -x "$candidate" ] && { [ -z "$openclaw_bin" ] || [ "$candidate" -nt "$openclaw_bin" ]; }; then
      openclaw_bin=$candidate
    fi
  done
fi
[ -x "${openclaw_bin:-}" ] || { echo "falta el binario openclaw (cargo build o OPENCLAW_BIN)" >&2; exit 1; }
front=openclaw-test-tls-front
cleanup() {
  docker rm -f "$front" >/dev/null 2>&1 || true
  for dir in "$OPENCLAW_APPS_STATE"/*/; do
    if [ -f "$dir/.env" ]; then
      (cd "$dir" && compose down -v --remove-orphans >/dev/null 2>&1) || true
    fi
  done
  rm -rf "$work"
}
trap cleanup EXIT

# docker compose with the app's own file list (COMPOSE_FILE in .env, else the default file).
compose() {
  local files
  files=$(sed -n 's/^COMPOSE_FILE=//p' .env)
  if [ -z "$files" ]; then
    files=compose.yml
    [ -f docker-compose.yml ] && files=docker-compose.yml
  fi
  COMPOSE_FILE=$files docker compose --env-file .env "$@"
}
# EXTRA_COMPOSE goes into the app's own COMPOSE_FILE, so openclaw-apps (backup, restore) uses it too.
add_extra_compose() {
  [ -n "${EXTRA_COMPOSE:-}" ] || return 0
  local env=$1/.env
  grep -q '^COMPOSE_FILE=' "$env" || echo "COMPOSE_FILE=$(cd "$1" && ls docker-compose.yml 2>/dev/null || echo compose.yml)" >> "$env"
  sed -i "s#^COMPOSE_FILE=.*#&:$EXTRA_COMPOSE#" "$env"
}
env_get() { sed -n "s/^$2=//p" "$OPENCLAW_APPS_STATE/$1/.env"; }

# expect <name> <expected status> <curl config> <curl args...>
# Secrets (headers, user) go in the curl config, read from a pipe, so they never appear in argv.
expect() {
  local name=$1 want=$2 config=$3 got
  shift 3
  got=$(curl -s --noproxy '*' --cacert "$OPENCLAW_TLS_DIR/cert.pem" -o /dev/null -w '%{http_code}' --max-time 30 \
    -K <(printf '%s\n' "$config") "$@" || true)
  echo "  $name: $got"
  [ "$got" = "$want" ]
}

# wait_http <url> <seconds>: until the app behind the TLS front answers (nginx says 502 until it is up).
wait_http() {
  local url=$1 deadline=$(( $(date +%s) + $2 )) code
  while :; do
    code=$(curl -s --noproxy '*' --cacert "$OPENCLAW_TLS_DIR/cert.pem" -o /dev/null -w '%{http_code}' --max-time 5 "$url" \
      || true)
    case $code in 000|502) ;; *) return 0 ;; esac
    [ "$(date +%s)" -lt "$deadline" ] || return 1
    sleep 5
  done
}

# psql <sslmode> through the pooler (session port 5432) with the Supabase image's own client, on the host
# network; the password goes in through the environment, never on the command line.
pooler_psql() {
  docker run --rm --network host -e PGPASSWORD -v "$OPENCLAW_TLS_DIR/cert.pem:/tmp/ca.pem:ro" \
    --entrypoint psql "$(sed -n 's/^ *image: \(supabase\/postgres:.*\)/\1/p' "$OPENCLAW_APPS_STATE/supabase/docker-compose.yml")" \
    "host=127.0.0.1 port=5432 dbname=postgres user=postgres.$(env_get supabase POOLER_TENANT_ID) sslmode=$1 sslrootcert=/tmp/ca.pem" \
    -tAc 'select 1' 2>&1
}

# Postgres clients on the LAN: refused without TLS, accepted with the system certificate verified.
check_postgres_tls() {
  local plain verified
  PGPASSWORD=$(env_get supabase POSTGRES_PASSWORD)
  export PGPASSWORD
  plain=$(pooler_psql disable) && { echo "  postgres sin TLS: aceptado ($plain)"; return 1; }
  echo "  postgres sin TLS: rechazado: ${plain##*FATAL:  }"
  verified=$(pooler_psql verify-ca) || { echo "  postgres TLS: $verified"; return 1; }
  echo "  postgres TLS verificado: $verified"
}

check() {
  local json='header = "Content-Type: application/json"
header = "X-Requested-With: XMLHttpRequest"'
  case $1 in
    univer)
      expect "oficina /" 200 "" https://127.0.0.1:8090/ &&
      expect "hoja de cálculo" 200 "" https://127.0.0.1:8090/sheets.html &&
      expect "documento" 200 "" https://127.0.0.1:8090/docs.html
      ;;
    invoiceninja)
      local login
      login=$(printf 'data = "{\\"email\\":\\"%s\\",\\"password\\":\\"%s\\"}"' \
        "$(env_get invoiceninja IN_USER_EMAIL)" "$(env_get invoiceninja IN_PASSWORD)")
      wait_http https://127.0.0.1:8080/ 300 &&
      expect "web" 200 "" https://127.0.0.1:8080/ &&
      expect "login admin" 200 "$json
$login" https://127.0.0.1:8080/api/v1/login &&
      expect "login incorrecto" 400 "$json" \
        --data '{"email":"nadie@openclaw.local","password":"incorrecta"}' https://127.0.0.1:8080/api/v1/login
      ;;
    supabase)
      local anon service dashboard
      anon=$(env_get supabase ANON_KEY) service=$(env_get supabase SERVICE_ROLE_KEY)
      dashboard="user = \"$(env_get supabase DASHBOARD_USERNAME):$(env_get supabase DASHBOARD_PASSWORD)\""
      expect "auth" 200 "header = \"apikey: $anon\"" https://127.0.0.1:8000/auth/v1/health &&
      expect "rest (service_role)" 200 "header = \"apikey: $service\"
header = \"Authorization: Bearer $service\"" https://127.0.0.1:8000/rest/v1/ &&
      expect "rest sin clave" 401 "" https://127.0.0.1:8000/rest/v1/ &&
      expect "studio sin clave" 401 "" https://127.0.0.1:8000/ &&
      expect "studio" 200 "$dashboard" https://127.0.0.1:8000/api/platform/profile &&
      expect "registro público cerrado" 422 "header = \"apikey: $anon\"
header = \"Content-Type: application/json\"" \
        --data '{"email":"intruso@example.com","password":"Intruso-12345"}' https://127.0.0.1:8000/auth/v1/signup &&
      check_postgres_tls
      ;;
    engram)
      expect "health" 200 "" https://127.0.0.1:4000/api/health
      ;;
  esac
}

# tool <name> <json input>: one tool call through the openclaw binary, with the test's access directory.
tool() {
  OPENCLAW_STATE_DIR=$work/openclaw OPENCLAW_CONFIG_PATH=$work/openclaw.json "$openclaw_bin" tools call "$1" --input "$2" 2>&1
}
# expect_tool <label> <pattern> <name> <json>: the call succeeds and its output matches the pattern.
expect_tool() {
  local out
  out=$(tool "$3" "$4") || { echo "  $1: falló: $out"; return 1; }
  grep -Eq "$2" <<<"$out" || { echo "  $1: inesperado: $out"; return 1; }
  echo "  $1: ok"
}
# refuse_tool <label> <name> <json>: the call is refused before reaching the app.
refuse_tool() {
  local out
  if out=$(tool "$2" "$3"); then echo "  $1: aceptado: $out"; return 1; fi
  echo "  $1: rechazado (${out##*error: })"
}

# OpenClaw's access to the app: the access file, real work through its tool, refusals, idempotent grant, revoke.
check_access() {
  local app=$1 file=$OPENCLAW_ACCESS_DIR/$1.json out id token
  "$openclaw_apps" grant "$app" || return 1
  [ "$app" = univer ] && { [ ! -e "$file" ] && echo "  sin API: sin archivo de acceso"; return; }
  [ "$(stat -c '%a %U' "$file")" = "640 root" ] || { echo "  archivo de acceso: $(stat -c '%a %U' "$file")"; return 1; }
  echo "  archivo de acceso: 640 root"
  OPENCLAW_STATE_DIR=$work/openclaw OPENCLAW_CONFIG_PATH=$work/openclaw.json "$openclaw_bin" tools list | grep -qx "$app" ||
    { echo "  la herramienta $app no aparece"; return 1; }
  case $app in
    supabase)
      expect_tool "SQL /pg/query" 'HTTP 20' supabase '{"method":"POST","path":"/pg/query","body":{"query":"create table if not exists public.openclaw_check (id serial primary key, name text not null); notify pgrst, '"'"'reload schema'"'"';"}}' &&
      sleep 3 &&
      expect_tool "REST insertar" 'HTTP 201' supabase '{"method":"POST","path":"/rest/v1/openclaw_check","headers":{"prefer":"return=representation"},"body":{"name":"desde openclaw"}}' &&
      expect_tool "REST leer" 'desde openclaw' supabase '{"method":"GET","path":"/rest/v1/openclaw_check","query":{"select":"name"}}' &&
      refuse_tool "ruta fuera de la API" supabase '{"method":"GET","path":"/etc/passwd"}' &&
      refuse_tool "ruta con .." supabase '{"method":"GET","path":"/rest/v1/../pg/query"}' &&
      refuse_tool "cabecera no permitida" supabase '{"method":"GET","path":"/rest/v1/","headers":{"authorization":"Bearer x"}}'
      ;;
    invoiceninja)
      out=$(tool invoiceninja '{"method":"POST","path":"/api/v1/clients","body":{"name":"Cliente OpenClaw"}}') ||
        { echo "  crear cliente: $out"; return 1; }
      id=$(sed 1d <<<"$out" | jq -r '.data.id')
      echo "  cliente creado: $id"
      expect_tool "crear factura" 'HTTP 200' invoiceninja \
        "{\"method\":\"POST\",\"path\":\"/api/v1/invoices\",\"body\":{\"client_id\":\"$id\",\"line_items\":[{\"product_key\":\"Servicio\",\"quantity\":1,\"cost\":100}]}}" &&
      expect_tool "listar facturas" "\"client_id\": ?\"$id\"" invoiceninja '{"method":"GET","path":"/api/v1/invoices"}' &&
      refuse_tool "ruta fuera de la API" invoiceninja '{"method":"GET","path":"/setup"}' &&
      token=$(env_get invoiceninja OPENCLAW_API_TOKEN) &&
      "$openclaw_apps" grant invoiceninja >/dev/null &&
      [ "$(env_get invoiceninja OPENCLAW_API_TOKEN)" = "$token" ] && echo "  grant repetido: mismo token"
      ;;
    engram)
      expect_tool "usuario" 'HTTP 200' engram '{"method":"GET","path":"/api/me"}'
      ;;
  esac || return 1
  "$openclaw_apps" revoke "$app"
  if [ -e "$file" ] || tool "$app" '{"method":"GET","path":"/api/"}' >/dev/null; then
    echo "  revoke: el acceso sigue"; return 1
  fi
  echo "  revoke: sin acceso"
  # An administrator's revoke survives enable (OpenClaw can run enable through the broker); grant undoes it.
  [ -e "$OPENCLAW_APPS_STATE/$app/.openclaw-revoked" ] || { echo "  revoke: sin marca"; return 1; }
  if ! "$openclaw_apps" grant "$app" >/dev/null || [ -e "$OPENCLAW_APPS_STATE/$app/.openclaw-revoked" ] ||
     [ ! -e "$file" ]; then
    echo "  grant tras revoke: sin acceso"; return 1
  fi
  echo "  revoke persistente; grant lo devuelve"
}

# Every container of the app runs with no-new-privileges and a process limit (openclaw-hardening.yml).
check_hardening() {
  local app=$1 id bad=0 count=0 opts
  for id in $(docker ps -q --filter "label=com.docker.compose.project=$app"); do
    count=$((count + 1))
    opts=$(docker inspect -f '{{.Name}} {{json .HostConfig.SecurityOpt}} {{.HostConfig.PidsLimit}}' "$id")
    if [[ $opts != *no-new-privileges:true* ]] || [[ $opts != *" 4096" ]]; then echo "  sin límites: $opts"; bad=1; fi
  done
  [ "$bad" = 0 ] && [ "$count" -gt 0 ] && echo "  $count contenedores con no-new-privileges y pids_limit 4096"
}

# A backup taken now, a change made after it, then a restore: the change is gone, the data before it is back,
# and the app (and OpenClaw's access to it) works again.
check_backup_restore() {
  local app=$1 file before after
  case $app in
    supabase) before=$(tool supabase '{"method":"GET","path":"/rest/v1/openclaw_check","query":{"select":"name"}}') ;;
    invoiceninja) before=$(tool invoiceninja '{"method":"GET","path":"/api/v1/invoices"}' | sed 1d | jq '.data | length') ;;
    *) before='' ;;
  esac
  file=$("$openclaw_apps" backup "$app" | tail -n 1) || { echo "  respaldo: falló"; return 1; }
  [ "$(stat -c '%a %U' "$file")" = "600 root" ] || { echo "  respaldo: permisos $(stat -c '%a %U' "$file")"; return 1; }
  echo "  respaldo: $(basename "$file") ($(du -h "$file" | cut -f1), 600 root)"
  case $app in
    supabase) tool supabase '{"method":"POST","path":"/rest/v1/openclaw_check","body":{"name":"despues del respaldo"}}' >/dev/null ;;
    invoiceninja)
      local id
      id=$(tool invoiceninja '{"method":"GET","path":"/api/v1/clients"}' | sed 1d | jq -r '.data[0].id')
      tool invoiceninja "{\"method\":\"POST\",\"path\":\"/api/v1/invoices\",\"body\":{\"client_id\":\"$id\",\"line_items\":[{\"product_key\":\"Extra\",\"quantity\":1,\"cost\":5}]}}" >/dev/null
      ;;
  esac
  "$openclaw_apps" restore "$app" "$file" --yes >/dev/null || { echo "  restaurar: falló"; return 1; }
  check "$app" >/dev/null || { echo "  tras restaurar: la app no responde"; return 1; }
  case $app in
    supabase) after=$(tool supabase '{"method":"GET","path":"/rest/v1/openclaw_check","query":{"select":"name"}}') ;;
    invoiceninja) after=$(tool invoiceninja '{"method":"GET","path":"/api/v1/invoices"}' | sed 1d | jq '.data | length') ;;
    *) after='' ;;
  esac
  if [ "$before" != "$after" ]; then echo "  restaurar: antes=$before después=$after"; return 1; fi
  echo "  restaurado: los datos volvieron al momento del respaldo${before:+ ($(tr '\n' ' ' <<<"$before" | cut -c1-80))}"
}

# ports <app>: public TLS port and the loopback port its containers publish.
ports() {
  case $1 in
    engram) echo "4000 14000" ;;
    invoiceninja) echo "8080 18080" ;;
    supabase) echo "8000 18000" ;;
    univer) echo "8090 18090" ;;
  esac
}

# The app's containers publish its web port on 127.0.0.1 only, and plain HTTP to the TLS port is redirected.
check_exposure() {
  local pub int published redirect
  read -r pub int <<<"$(ports "$1")"
  published=$(docker ps --filter "label=com.docker.compose.project=$1" --format '{{.Ports}}')
  if ! grep -q "127.0.0.1:$int->" <<<"$published" || grep -Eq "(0\.0\.0\.0|\[::\]):($int|$pub)->" <<<"$published"; then
    echo "  publicación: $published"
    return 1
  fi
  echo "  solo 127.0.0.1:$int"
  redirect=$(curl -s --noproxy '*' -o /dev/null -w '%{http_code} %{redirect_url}' --max-time 10 "http://127.0.0.1:$pub/")
  echo "  http plano: $redirect"
  [ "$redirect" = "301 https://127.0.0.1:$pub/" ]
}

# The system's nginx fronts, unchanged, in a container: sites as conf.d/*.conf, the stock default.conf blanked.
start_front() {
  local site mounts=()
  "$here/rootfs/usr/local/sbin/openclaw-tls-cert" >/dev/null
  : > "$work/empty.conf"
  for site in "$here"/rootfs/etc/nginx/sites-available/openclaw-app-*; do
    mounts+=(-v "$site:/etc/nginx/conf.d/${site##*/}.conf:ro")
  done
  docker run -d --name "$front" --network host \
    -v "$work/empty.conf:/etc/nginx/conf.d/default.conf:ro" \
    -v "$here/rootfs/etc/nginx/conf.d/openclaw-upgrade.conf:/etc/nginx/conf.d/openclaw-upgrade.conf:ro" \
    -v "$here/rootfs/etc/nginx/snippets:/etc/nginx/snippets:ro" \
    -v "$OPENCLAW_TLS_DIR:/var/lib/openclaw-tls:ro" \
    "${mounts[@]}" nginx:1.30.8-alpine >/dev/null
  sleep 2
  [ "$(docker inspect -f '{{.State.Running}}' "$front")" = true ] || { docker logs "$front"; return 1; }
}

"$here/apps/stage.sh" "$OPENCLAW_APPS_TEMPLATES" >/dev/null
start_front
openclaw_apps=$here/rootfs/usr/local/sbin/openclaw-apps
printf '{"tools":{"appsAccessDir":"%s","appsBrokerSocket":"%s"}}\n' "$OPENCLAW_ACCESS_DIR" "$work/broker.sock" \
  > "$work/openclaw.json"
failed=()
for app in "${apps[@]}"; do
  echo "== $app"
  dir=$("$openclaw_apps" init "$app")
  add_extra_compose "$dir"
  if (cd "$dir" && compose up --detach --wait --wait-timeout 1800 --remove-orphans) && check "$app" \
     && check_exposure "$app" && check_hardening "$app" && check_access "$app" && check_backup_restore "$app"; then
    echo "  OK"
  else
    echo "  FALLO"
    (cd "$dir" && compose ps -a && compose logs --tail 60) || true
    failed+=("$app")
  fi
  (cd "$dir" && compose down -v --remove-orphans >/dev/null 2>&1) || true
done

[ ${#failed[@]} -eq 0 ] || { echo "fallaron: ${failed[*]}" >&2; exit 1; }
echo "todas las apps respondieron por TLS"
