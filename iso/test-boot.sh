#!/bin/bash
# Boot the ISO in QEMU (BIOS or UEFI) and check that the live system reaches a login prompt
# and that the OpenClaw Gateway answers /health over TLS (nginx) through a forwarded port.
#
#   iso/test-boot.sh build/openclaw-0.1.0-amd64.iso bios|uefi
#   iso/test-boot.sh build/disk.img bios|uefi      (a disk installed with iso/test-install.py)
set -euo pipefail

iso=${1:?usage: test-boot.sh <iso|disk.img> [bios|uefi]}
mode=${2:-bios}
port=${PORT:-28789}
timeout=${BOOT_TIMEOUT:-1200}
log=${LOG:-$(dirname "$iso")/boot-$mode.log}

for tool in qemu-system-x86_64 curl; do
  command -v "$tool" >/dev/null || { echo "missing $tool: apt-get install qemu-system-x86 curl ovmf" >&2; exit 1; }
done
accel=(-accel tcg)
[ -w /dev/kvm ] && accel=(-accel kvm -cpu host)
firmware=()
if [ "$mode" = uefi ]; then
  code="" vars_src=""
  for suffix in _4M ""; do
    if [ -f "/usr/share/OVMF/OVMF_CODE$suffix.fd" ] && [ -f "/usr/share/OVMF/OVMF_VARS$suffix.fd" ]; then
      code=/usr/share/OVMF/OVMF_CODE$suffix.fd vars_src=/usr/share/OVMF/OVMF_VARS$suffix.fd
      break
    fi
  done
  [ -n "$code" ] || { echo "OVMF not found: apt-get install ovmf" >&2; exit 1; }
  vars=$(mktemp)
  cp "$vars_src" "$vars"
  firmware=(-drive "if=pflash,format=raw,readonly=on,file=$code" -drive "if=pflash,format=raw,file=$vars")
fi

media=(-cdrom "$iso" -boot d)
[[ "$iso" == *.iso ]] || media=(-drive "file=$iso,if=virtio,format=raw" -boot c)

: > "$log"
qemu-system-x86_64 "${accel[@]}" -m 2048 -smp 2 "${firmware[@]}" \
  "${media[@]}" \
  -netdev "user,id=n0,hostfwd=tcp:127.0.0.1:$port-:18789" -device virtio-net-pci,netdev=n0 \
  -display none -serial "file:$log" -monitor none &
qemu=$!
trap 'kill $qemu 2>/dev/null || true; [ -n "${vars:-}" ] && rm -f "$vars"' EXIT

start=$(date +%s)
login=0
health=""
while [ $(( $(date +%s) - start )) -lt "$timeout" ]; do
  kill -0 "$qemu" 2>/dev/null || { echo "qemu exited early" >&2; break; }
  grep -q 'login:' "$log" && login=1
  if [ "$login" = 1 ]; then
    # Self-signed per machine: the check is that TLS answers and proxies to the gateway.
    health=$(curl -s --insecure --noproxy '*' --max-time 5 "https://127.0.0.1:$port/health" || true)
    [ -n "$health" ] && break
  fi
  sleep 5
done
elapsed=$(( $(date +%s) - start ))

echo "mode=$mode elapsed=${elapsed}s login=$login"
echo "health=$health"
grep -E 'Started openclaw-gateway|OpenClaw Gateway|gateway listening' "$log" | tail -3 || true
[ "$login" = 1 ] && [[ "$health" == *'"ok":true'* ]]
