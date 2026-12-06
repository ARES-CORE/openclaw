#!/usr/bin/env python3
"""Install the live ISO onto a raw disk image through the serial console, unattended.

    python3 iso/test-install.py build/openclaw-0.1.0-amd64.iso build/disk.img [bios|uefi]
    iso/test-boot.sh build/disk.img bios        # then boot the installed disk

Creates the disk image (4 GiB) if missing, logs in as the live user, runs openclaw-install on
/dev/vda with a throwaway admin account and exits 0 only if the installer returned 0.
"""
import os, socket, subprocess, sys, tempfile, time

if len(sys.argv) < 3:
    sys.exit(__doc__)
iso, disk = sys.argv[1:3]
uefi = len(sys.argv) > 3 and sys.argv[3] == "uefi"
workdir = tempfile.mkdtemp(prefix="openclaw-install-test.")
sock_path = os.path.join(workdir, "serial.sock")
log_path = os.path.splitext(disk)[0] + "-install.log"
if not os.path.exists(disk):
    with open(disk, "wb") as f:
        f.truncate(4 << 30)
fw = []
if uefi:
    pair = next(((c, v) for c, v in (
        (f"/usr/share/OVMF/OVMF_CODE{x}.fd", f"/usr/share/OVMF/OVMF_VARS{x}.fd") for x in ("_4M", ""))
        if os.path.exists(c) and os.path.exists(v)), None)
    if pair is None:
        sys.exit("OVMF not found: apt-get install ovmf")
    vars_copy = sock_path + ".vars"
    subprocess.run(["cp", pair[1], vars_copy], check=True)
    fw = ["-drive", f"if=pflash,format=raw,readonly=on,file={pair[0]}",
          "-drive", f"if=pflash,format=raw,file={vars_copy}"]
if os.path.exists(sock_path):
    os.unlink(sock_path)
qemu = subprocess.Popen(["qemu-system-x86_64", "-accel", "tcg", "-m", "2048", "-smp", "2", *fw,
    "-cdrom", iso, "-drive", f"file={disk},if=virtio,format=raw", "-boot", "d",
    "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
    "-display", "none", "-serial", f"unix:{sock_path},server=on,wait=off", "-monitor", "none"])
for _ in range(100):
    if os.path.exists(sock_path):
        break
    time.sleep(0.1)
s = socket.socket(socket.AF_UNIX); s.connect(sock_path); s.settimeout(1)
buf = b""
log = open(log_path, "wb")

def expect(pat, timeout):
    global buf
    end = time.time() + timeout
    while time.time() < end:
        if pat.encode() in buf:
            buf = buf[buf.index(pat.encode()) + len(pat):]
            return
        try:
            d = s.recv(4096)
            log.write(d); log.flush(); buf += d
        except socket.timeout:
            pass
    qemu.kill(); sys.exit(f"timeout waiting for {pat!r}")

def send(line):
    s.sendall(line.encode() + b"\r"); time.sleep(0.5)

try:
    expect("login:", 900); time.sleep(3); send("claw")
    expect("$ ", 120)
    send("sudo openclaw-install /dev/vda; echo INSTALL_RC_$((6*7))=$?")
    expect("para confirmar:", 120); send("/dev/vda")
    expect("administrador:", 60); send("admin1")
    expect("Contrase", 60); send("Prueba-123")
    expect("Repite", 60); send("Prueba-123")
    expect("INSTALL_RC_42=", 1800)
    time.sleep(1)
    try:
        d = s.recv(4096); log.write(d); buf += d
    except socket.timeout:
        pass
    rc = buf.strip().split(b"\r")[0].split(b"\n")[0].strip().decode(errors="replace")
    print("INSTALL_RC", rc, flush=True)
    send("sudo poweroff")
    try:
        qemu.wait(timeout=180)
    except subprocess.TimeoutExpired:
        qemu.kill(); qemu.wait()
    sys.exit(0 if rc == "0" else 1)
finally:
    if qemu.poll() is None:
        qemu.kill()
    subprocess.run(["rm", "-rf", workdir])
