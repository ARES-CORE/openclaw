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
# EXTRA_COMPOSE=<file> adds a compose override to every app (for registry mirrors in restricted networks).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
apps=("$@")
[ ${#apps[@]} -gt 0 ] || apps=(univer invoiceninja supabase engram)

work=$(mktemp -d)
export OPENCLAW_APPS_TEMPLATES=$work/templates OPENCLAW_APPS_STATE=$work/state OPENCLAW_TLS_DIR=$work/tls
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

# docker compose with the app's own file list (COMPOSE_FILE in .env, else the default file) plus EXTRA_COMPOSE.
compose() {
  local files
  files=$(sed -n 's/^COMPOSE_FILE=//p' .env)
  if [ -z "$files" ]; then
    files=compose.yml
    [ -f docker-compose.yml ] && files=docker-compose.yml
  fi
  [ -z "${EXTRA_COMPOSE:-}" ] || files=$files:$EXTRA_COMPOSE
  COMPOSE_FILE=$files docker compose --env-file .env "$@"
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
      check_postgres_tls
      ;;
    engram)
      expect "health" 200 "" https://127.0.0.1:4000/api/health
      ;;
  esac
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
failed=()
for app in "${apps[@]}"; do
  echo "== $app"
  dir=$("$openclaw_apps" init "$app")
  if (cd "$dir" && compose up --detach --build --wait --wait-timeout 1800 --remove-orphans) && check "$app" \
     && check_exposure "$app"; then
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
