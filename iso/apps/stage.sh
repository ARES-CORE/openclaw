#!/bin/bash
# Assemble the optional app templates into <dest> (the layout installed at /usr/share/openclaw/apps).
# Builds the office web app first when its build output is missing.
#
#   iso/apps/stage.sh <dest>
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dest=${1:?usage: stage.sh <dest>}

if [ ! -f "$here/univer/web/dist/index.html" ]; then
  (cd "$here/univer/web" && npm ci --ignore-scripts --no-audit --no-fund && npm run build)
fi

install -d -m 0755 "$dest"
for app in engram invoiceninja ollama searxng supabase; do
  rm -rf "${dest:?}/$app"
  cp -a "$here/$app" "$dest/"
done
rm -rf "${dest:?}/univer"
install -d -m 0755 "$dest/univer"
install -m 0644 "$here/univer/compose.yml" "$dest/univer/"
cp -a "$here/univer/web/dist" "$dest/univer/web"
chmod -R u=rwX,go=rX "$dest"
