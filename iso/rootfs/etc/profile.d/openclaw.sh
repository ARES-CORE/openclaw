# shellcheck shell=sh
# Console hint for the OpenClaw appliance.
if [ -n "$PS1" ] && [ -z "$OPENCLAW_HINT_SHOWN" ]; then
  export OPENCLAW_HINT_SHOWN=1
  ip4=$(ip -4 -o addr show scope global 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | head -1)
  echo "OpenClaw Gateway (TLS): https://${ip4:-<sin red>}:18789  ·  estado: systemctl status openclaw-gateway nginx"
  echo "Huella del certificado: sudo openclaw-tls-cert --fingerprint"
  echo "Token: sudo openclaw-token  ·  Clave del modelo: sudo openclaw-setkey  ·  Instalar a disco: sudo openclaw-install"
  echo "Apps (memoria, facturación, base de datos, oficina): openclaw-apps list"
fi
