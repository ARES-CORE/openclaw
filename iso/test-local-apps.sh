#!/bin/bash
# The apps only OpenClaw uses (ollama: local model, searxng: web search), started the way the installed
# system does (openclaw-apps init + docker compose up): each publishes only on 127.0.0.1, answers its API,
# and searxng's grant gives the openclaw binary its `web_search` tool. Everything is removed at the end.
# Needs root, Docker and Docker Compose; ports 11434 and 18888 must be free.
#
#   sudo iso/test-local-apps.sh            both
#   sudo iso/test-local-apps.sh searxng    one
#
# Model downloads and search engines need the internet: where the network blocks them the script says so
# and checks only what runs on this machine.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
apps=("$@")
[ ${#apps[@]} -gt 0 ] || apps=(searxng ollama)
openclaw_bin=${OPENCLAW_BIN:-$here/../target/debug/openclaw}
[ -x "$openclaw_bin" ] || { echo "falta el binario openclaw (cargo build o OPENCLAW_BIN)" >&2; exit 1; }

work=$(mktemp -d)
export OPENCLAW_APPS_TEMPLATES=$work/templates OPENCLAW_APPS_STATE=$work/state
export OPENCLAW_ACCESS_DIR=$work/access OPENCLAW_ACCESS_GROUP=root
cleanup() {
  for dir in "$OPENCLAW_APPS_STATE"/*/; do
    if [ -f "$dir/.env" ]; then
      (cd "$dir" && docker compose --env-file .env down -v >/dev/null 2>&1) || true
    fi
  done
  rm -rf "$work"
}
trap cleanup EXIT
"$here/apps/stage.sh" "$OPENCLAW_APPS_TEMPLATES" >/dev/null
openclaw_apps=$here/rootfs/usr/local/sbin/openclaw-apps
printf '{ tools: { appsAccessDir: "%s" } }\n' "$OPENCLAW_ACCESS_DIR" > "$work/openclaw.json"
tool() {
  OPENCLAW_STATE_DIR=$work/openclaw OPENCLAW_CONFIG_PATH=$work/openclaw.json "$openclaw_bin" tools "$@" 2>&1
}

loopback_only() {
  local published
  published=$(docker ps --filter "label=com.docker.compose.project=$1" --format '{{.Ports}}')
  if grep -q "127.0.0.1:$2->" <<<"$published" && ! grep -Eq "(0\.0\.0\.0|\[::\]):" <<<"$published"; then
    echo "  publicado solo en 127.0.0.1:$2"
  else
    echo "  publicación: $published"; return 1
  fi
}

failed=0
for app in "${apps[@]}"; do
  echo "== $app"
  dir=$("$openclaw_apps" init "$app")
  [ "$(stat -c %a "$dir/.env")" = 600 ] || { echo "  .env no es 600"; failed=1; continue; }
  (cd "$dir" && docker compose --env-file .env up --detach --wait --wait-timeout 600) >/dev/null
  case $app in
    searxng)
      loopback_only searxng 18888 || failed=1
      "$openclaw_apps" grant searxng >/dev/null || { echo "  grant falló"; failed=1; continue; }
      if tool list | grep -qx web_search; then echo "  herramienta web_search disponible"
      else echo "  sin web_search"; failed=1; fi
      if out=$(tool call web_search --input '{"query":"openclaw"}'); then
        echo "  web_search: ${out%%$'\n'*}"
      else
        echo "  web_search falló: $out"; failed=1
      fi
      ;;
    ollama)
      loopback_only ollama 11434 || failed=1
      echo "  modelo elegido por memoria: $(sed -n 's/^OLLAMA_MODEL=//p' "$dir/.env")"
      if version=$(curl -sf --noproxy '*' http://127.0.0.1:11434/api/version); then echo "  API: $version"
      else echo "  la API no responde"; failed=1; fi
      ;;
  esac
done
if [ "$failed" != 0 ]; then echo "RESULTADO: FALLOS"; exit 1; fi
echo "RESULTADO: OK"
