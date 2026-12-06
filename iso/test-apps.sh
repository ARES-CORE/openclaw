#!/bin/bash
# Start each optional app the way the installed system does (openclaw-apps init + docker compose up),
# check it answers over HTTP, then remove it with its data. Needs root, Docker and Docker Compose.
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
export OPENCLAW_APPS_TEMPLATES=$work/templates OPENCLAW_APPS_STATE=$work/state
cleanup() {
  for dir in "$OPENCLAW_APPS_STATE"/*/; do
    if [ -f "$dir/.env" ]; then
      (cd "$dir" && compose down -v --remove-orphans >/dev/null 2>&1) || true
    fi
  done
  rm -rf "$work"
}
trap cleanup EXIT

compose() {
  local files=() main=compose.yml
  [ -f docker-compose.yml ] && main=docker-compose.yml
  if [ -n "${EXTRA_COMPOSE:-}" ]; then files=(-f "$main" -f "$EXTRA_COMPOSE"); fi
  docker compose "${files[@]}" --env-file .env "$@"
}
env_get() { sed -n "s/^$2=//p" "$OPENCLAW_APPS_STATE/$1/.env"; }

# expect <name> <expected status> <curl config> <curl args...>
# Secrets (headers, user) go in the curl config, read from a pipe, so they never appear in argv.
expect() {
  local name=$1 want=$2 config=$3 got
  shift 3
  got=$(curl -s --noproxy '*' -o /dev/null -w '%{http_code}' --max-time 30 -K <(printf '%s\n' "$config") "$@" || true)
  echo "  $name: $got"
  [ "$got" = "$want" ]
}

# wait_http <url> <seconds>: until the URL answers at all (any HTTP status).
wait_http() {
  local url=$1 deadline=$(( $(date +%s) + $2 ))
  until [ "$(curl -s --noproxy '*' -o /dev/null -w '%{http_code}' --max-time 5 "$url" || true)" != 000 ]; do
    [ "$(date +%s)" -lt "$deadline" ] || return 1
    sleep 5
  done
}

check() {
  local json='header = "Content-Type: application/json"
header = "X-Requested-With: XMLHttpRequest"'
  case $1 in
    univer)
      expect "oficina /" 200 "" http://127.0.0.1:8090/ &&
      expect "hoja de cálculo" 200 "" http://127.0.0.1:8090/sheets.html &&
      expect "documento" 200 "" http://127.0.0.1:8090/docs.html
      ;;
    invoiceninja)
      local login
      login=$(printf 'data = "{\\"email\\":\\"%s\\",\\"password\\":\\"%s\\"}"' \
        "$(env_get invoiceninja IN_USER_EMAIL)" "$(env_get invoiceninja IN_PASSWORD)")
      wait_http http://127.0.0.1:8080/ 300 &&
      expect "web" 200 "" http://127.0.0.1:8080/ &&
      expect "login admin" 200 "$json
$login" http://127.0.0.1:8080/api/v1/login &&
      expect "login incorrecto" 400 "$json" \
        --data '{"email":"nadie@openclaw.local","password":"incorrecta"}' http://127.0.0.1:8080/api/v1/login
      ;;
    supabase)
      local anon service dashboard
      anon=$(env_get supabase ANON_KEY) service=$(env_get supabase SERVICE_ROLE_KEY)
      dashboard="user = \"$(env_get supabase DASHBOARD_USERNAME):$(env_get supabase DASHBOARD_PASSWORD)\""
      expect "auth" 200 "header = \"apikey: $anon\"" http://127.0.0.1:8000/auth/v1/health &&
      expect "rest (service_role)" 200 "header = \"apikey: $service\"
header = \"Authorization: Bearer $service\"" http://127.0.0.1:8000/rest/v1/ &&
      expect "rest sin clave" 401 "" http://127.0.0.1:8000/rest/v1/ &&
      expect "studio sin clave" 401 "" http://127.0.0.1:8000/ &&
      expect "studio" 200 "$dashboard" http://127.0.0.1:8000/api/platform/profile
      ;;
    engram)
      expect "health" 200 "" http://127.0.0.1:4000/api/health
      ;;
  esac
}

"$here/apps/stage.sh" "$OPENCLAW_APPS_TEMPLATES" >/dev/null
openclaw_apps=$here/rootfs/usr/local/sbin/openclaw-apps
failed=()
for app in "${apps[@]}"; do
  echo "== $app"
  dir=$("$openclaw_apps" init "$app")
  if (cd "$dir" && compose up --detach --build --wait --wait-timeout 1800 --remove-orphans) && check "$app"; then
    echo "  OK"
  else
    echo "  FALLO"
    (cd "$dir" && compose ps -a && compose logs --tail 60) || true
    failed+=("$app")
  fi
  (cd "$dir" && compose down -v --remove-orphans >/dev/null 2>&1) || true
done

[ ${#failed[@]} -eq 0 ] || { echo "fallaron: ${failed[*]}" >&2; exit 1; }
echo "todas las apps respondieron"
